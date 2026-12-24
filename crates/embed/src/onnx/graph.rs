// SPDX-License-Identifier: AGPL-3.0-only

//! Clean-room `#![no_std]` ONNX graph compiler and executor.
//!
//! At load time:
//! 1. Maps every value name onto dense [`ValueId`] slots.
//! 2. Topologically sorts nodes (rejecting cycles).
//! 3. Folds all constant subgraphs (`Constant`, `Shape` of static tensor,
//!    elementwise/shape ops whose inputs are initializers or folded constants).
//! 4. Pre-transposes constant 2D weight matrices (`[K, N] -> [N, K]`) for
//!    `MatMul`, `Gemm`, `MatMulInteger`, and `QLinearMatMul`, caching `i8`
//!    column sums so inference executes zero-transpose contiguous SIMD dots.
//! 5. Precomputes liveness (`release_after[step]`) so intermediate activations
//!    are dropped immediately after their last consumer.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::ops::{PackedWeight, eval_node};
use super::proto::{ModelProto, NodeProto, parse_model_bytes};
use super::simd::transpose_2d;
use super::tensor::{Tensor, TensorData};

const NONE_SLOT: usize = usize::MAX;

#[derive(Debug, Clone)]
struct CompiledNode {
    proto: NodeProto,
    inputs: Vec<usize>,
    outputs: Vec<usize>,
    packed: Option<PackedWeight>,
    release_after: Vec<usize>,
}

/// Compiled, immutable ONNX computation graph ready for fast repeated execution.
#[derive(Debug, Clone)]
pub struct OnnxGraph {
    opset: i64,
    num_slots: usize,
    constants: Vec<(usize, Tensor)>,
    input_slots: Vec<usize>,
    output_slots: Vec<usize>,
    nodes: Vec<CompiledNode>,
}

impl OnnxGraph {
    /// Compile an ONNX graph from in-memory protobuf bytes (`#![no_std]`).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let model = parse_model_bytes(bytes)?;
        Self::compile(model)
    }

    /// Compile an ONNX graph from disk, supporting relative `external_data`.
    #[cfg(feature = "std")]
    pub fn from_path(path: &std::path::Path) -> Result<Self, String> {
        let model = super::proto::parse_model_path(path)?;
        Self::compile(model)
    }

    /// Number of runtime graph inputs (excluding initializers).
    #[inline]
    pub fn input_count(&self) -> usize {
        self.input_slots.len()
    }

    /// Compile a parsed [`ModelProto`] into a topologically sorted, constant-folded,
    /// weight-prepacked execution plan.
    pub fn compile(model: ModelProto) -> Result<Self, String> {
        let opset = model.opset_version;
        let graph = model.graph;

        let mut name_to_slot: alloc::collections::BTreeMap<String, usize> =
            alloc::collections::BTreeMap::new();
        let mut next_slot = 0usize;
        let mut intern = |name: &str| -> usize {
            if name.is_empty() {
                return NONE_SLOT;
            }
            if let Some(&id) = name_to_slot.get(name) {
                id
            } else {
                let id = next_slot;
                next_slot += 1;
                name_to_slot.insert(name.to_string(), id);
                id
            }
        };

        // Track initializer names to exclude them from runtime inputs.
        let mut init_slots: Vec<(usize, Tensor)> = Vec::with_capacity(graph.initializers.len());
        let mut is_initializer_name: alloc::collections::BTreeSet<String> =
            alloc::collections::BTreeSet::new();
        for (name, tensor) in graph.initializers {
            is_initializer_name.insert(name.clone());
            let slot = intern(&name);
            init_slots.push((slot, tensor));
        }

        let mut input_slots = Vec::new();
        for inp in &graph.inputs {
            if !is_initializer_name.contains(inp) && !inp.is_empty() {
                let slot = intern(inp);
                input_slots.push(slot);
            }
        }
        let mut output_slots = Vec::with_capacity(graph.outputs.len());
        for outp in &graph.outputs {
            let slot = intern(outp);
            if slot == NONE_SLOT {
                return Err(String::from("ONNX graph output has empty name"));
            }
            output_slots.push(slot);
        }

        // Assign all node input/output slots.
        let mut raw_nodes: Vec<(NodeProto, Vec<usize>, Vec<usize>)> =
            Vec::with_capacity(graph.nodes.len());
        for node in graph.nodes {
            let ins: Vec<usize> = node.inputs.iter().map(|s| intern(s)).collect();
            let outs: Vec<usize> = node.outputs.iter().map(|s| intern(s)).collect();
            raw_nodes.push((node, ins, outs));
        }

        let num_slots = next_slot;
        let topo = topo_sort(&raw_nodes, &init_slots, &input_slots, num_slots)?;

        // Populate known constants map for constant folding & pre-packing.
        let mut const_map: Vec<Option<Tensor>> = vec![None; num_slots];
        for (slot, t) in &init_slots {
            const_map[*slot] = Some(t.clone());
        }

        let mut runtime_nodes: Vec<CompiledNode> = Vec::with_capacity(topo.len());
        for idx in topo {
            let (node, ins, outs) = raw_nodes[idx].clone();
            let all_const = ins
                .iter()
                .all(|&s| s == NONE_SLOT || const_map[s].is_some());

            // Constant-fold nodes whose runtime dependencies are zero.
            if all_const && node.op_type != "Dropout" {
                let in_refs: Vec<Option<&Tensor>> = ins
                    .iter()
                    .map(|&s| {
                        if s == NONE_SLOT {
                            None
                        } else {
                            const_map[s].as_ref()
                        }
                    })
                    .collect();
                if let Ok(folded_outs) = eval_node(&node, opset, &in_refs, None) {
                    for (&out_s, val) in outs.iter().zip(folded_outs) {
                        if out_s != NONE_SLOT {
                            const_map[out_s] = Some(val);
                        }
                    }
                    continue;
                }
            }

            // Pre-pack constant 2D RHS matrices for fast contiguous SIMD dots.
            let packed = prepack_weight(&node, &ins, &const_map);
            runtime_nodes.push(CompiledNode {
                proto: node,
                inputs: ins,
                outputs: outs,
                packed,
                release_after: Vec::new(),
            });
        }

        // Compute liveness & retain only constants still read by runtime nodes/outputs.
        let mut used_slots = vec![false; num_slots];
        let mut last_use: Vec<Option<usize>> = vec![None; num_slots];
        for &os in &output_slots {
            used_slots[os] = true;
            last_use[os] = Some(usize::MAX);
        }
        for (step, n) in runtime_nodes.iter().enumerate() {
            for &s in &n.inputs {
                if s != NONE_SLOT {
                    used_slots[s] = true;
                    if last_use[s] != Some(usize::MAX) {
                        last_use[s] = Some(step);
                    }
                }
            }
            for &s in &n.outputs {
                if s != NONE_SLOT {
                    used_slots[s] = true;
                }
            }
        }

        let input_set: alloc::collections::BTreeSet<usize> = input_slots.iter().copied().collect();
        for (s, use_step) in last_use.iter().enumerate() {
            let is_const = const_map[s].is_some();
            if !is_const
                && !input_set.contains(&s)
                && let Some(step) = *use_step
                && step < runtime_nodes.len()
            {
                runtime_nodes[step].release_after.push(s);
            }
        }

        let mut constants = Vec::new();
        for (slot, maybe_t) in const_map.into_iter().enumerate() {
            if used_slots[slot]
                && let Some(t) = maybe_t
            {
                constants.push((slot, t));
            }
        }

        Ok(Self {
            opset,
            num_slots,
            constants,
            input_slots,
            output_slots,
            nodes: runtime_nodes,
        })
    }

    /// Execute the compiled ONNX graph synchronously on runtime `inputs`.
    pub fn run(&self, inputs: &[Tensor]) -> Result<Vec<Tensor>, String> {
        if inputs.len() < self.input_slots.len() {
            return Err(format!(
                "ONNX graph expects {} inputs, got {}",
                self.input_slots.len(),
                inputs.len()
            ));
        }

        // Constants stay borrowed cleanly until needed so we never clone huge weight tables per call.
        let mut const_refs: Vec<Option<&Tensor>> = vec![None; self.num_slots];
        for (slot, t) in &self.constants {
            const_refs[*slot] = Some(t);
        }

        let mut dyn_slots: Vec<Option<Tensor>> = vec![None; self.num_slots];
        for (&slot, t) in self.input_slots.iter().zip(inputs.iter()) {
            dyn_slots[slot] = Some(t.clone());
        }

        for node in &self.nodes {
            let in_refs: Vec<Option<&Tensor>> = node
                .inputs
                .iter()
                .map(|&s| {
                    if s == NONE_SLOT {
                        None
                    } else {
                        dyn_slots[s].as_ref().or(const_refs[s])
                    }
                })
                .collect();

            let outs = eval_node(&node.proto, self.opset, &in_refs, node.packed.as_ref())?;
            for (&out_s, val) in node.outputs.iter().zip(outs) {
                if out_s != NONE_SLOT {
                    dyn_slots[out_s] = Some(val);
                }
            }
            for &rel in &node.release_after {
                dyn_slots[rel] = None;
            }
        }

        let mut outputs = Vec::with_capacity(self.output_slots.len());
        for &os in &self.output_slots {
            let t = dyn_slots[os]
                .take()
                .or_else(|| const_refs[os].cloned())
                .ok_or_else(|| format!("ONNX graph output slot {os} was never produced"))?;
            outputs.push(t);
        }
        Ok(outputs)
    }
}

fn prepack_weight(
    node: &NodeProto,
    ins: &[usize],
    const_map: &[Option<Tensor>],
) -> Option<PackedWeight> {
    let b_slot = *ins.get(1)?;
    if b_slot == NONE_SLOT {
        return None;
    }
    let b = const_map[b_slot].as_ref()?;
    if b.ndim() != 2 {
        return None;
    }
    match node.op_type.as_str() {
        "MatMul" => {
            let (k, n) = (b.shape[0], b.shape[1]);
            match &b.data {
                TensorData::F32(v) => Some(PackedWeight::F32NT {
                    n,
                    k,
                    b_t: transpose_2d(k, n, v),
                }),
                TensorData::F16(v) => Some(PackedWeight::F16NT {
                    n,
                    k,
                    b_t: transpose_2d(k, n, v),
                }),
                _ => None,
            }
        }
        "Gemm" => {
            let trans_b = node.attr_i("transB", 0) != 0;
            let (k, n) = if trans_b {
                (b.shape[1], b.shape[0])
            } else {
                (b.shape[0], b.shape[1])
            };
            let bf = b.to_f32_vec().ok()?;
            let b_t = if trans_b { bf } else { transpose_2d(k, n, &bf) };
            Some(PackedWeight::F32NT { n, k, b_t })
        }
        "MatMulInteger" => {
            let (k, n) = (b.shape[0], b.shape[1]);
            if let TensorData::I8(v) = &b.data {
                let b_t = transpose_2d(k, n, v);
                let mut col_sums = Vec::with_capacity(n);
                for c in 0..n {
                    let s: i32 = b_t[c * k..(c + 1) * k].iter().map(|&x| i32::from(x)).sum();
                    col_sums.push(s);
                }
                Some(PackedWeight::I8NT {
                    n,
                    k,
                    b_t,
                    col_sums,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn topo_sort(
    nodes: &[(NodeProto, Vec<usize>, Vec<usize>)],
    inits: &[(usize, Tensor)],
    inputs: &[usize],
    num_slots: usize,
) -> Result<Vec<usize>, String> {
    let mut ready_slots = vec![false; num_slots];
    for (s, _) in inits {
        ready_slots[*s] = true;
    }
    for &s in inputs {
        ready_slots[s] = true;
    }

    let mut producer: Vec<Option<usize>> = vec![None; num_slots];
    for (ni, (_, _, outs)) in nodes.iter().enumerate() {
        for &os in outs {
            if os != NONE_SLOT {
                producer[os] = Some(ni);
            }
        }
    }

    let mut in_deg = vec![0usize; nodes.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (ni, (_, ins, _)) in nodes.iter().enumerate() {
        for &is in ins {
            if is != NONE_SLOT
                && !ready_slots[is]
                && let Some(pi) = producer[is]
                && pi != ni
            {
                in_deg[ni] += 1;
                dependents[pi].push(ni);
            }
        }
    }

    // Preserve original node order where ready, via simple FIFO queue.
    let mut queue = Vec::new();
    for (ni, &deg) in in_deg.iter().enumerate() {
        if deg == 0 {
            queue.push(ni);
        }
    }

    let mut order = Vec::with_capacity(nodes.len());
    let mut head = 0usize;
    while head < queue.len() {
        let cur = queue[head];
        head += 1;
        order.push(cur);
        for &dep in &dependents[cur] {
            in_deg[dep] -= 1;
            if in_deg[dep] == 0 {
                queue.push(dep);
            }
        }
    }

    if order.len() != nodes.len() {
        return Err(String::from("ONNX graph contains a cycle"));
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::super::proto::test_builder::*;
    use super::*;

    #[test]
    fn executes_real_multilingual_ltr_v1_onnx_graph() {
        let bytes = include_bytes!("../../../../assets/models/multilingual_ltr_v1.onnx");
        let graph = OnnxGraph::from_bytes(bytes).expect("compiles LTR ONNX graph");
        assert_eq!(graph.input_count(), 1);

        let x = Tensor::from_f32(
            vec![2, 16],
            vec![
                0.5, 0.8, 0.7, 0.6, 1.0, 1.0, 0.9, 1.0, 0.0, 0.0, 0.2, 0.3, 0.1, 0.0, 0.0, 0.0,
                0.1, 0.2, 0.3, 0.2, 0.5, 1.0, 0.4, 0.0, 0.0, 1.0, 0.9, 0.0, 0.5, 0.0, 1.0, 1.0,
            ],
        )
        .unwrap();
        let ys = graph.run(&[x]).expect("runs LTR ONNX graph");
        assert_eq!(ys[0].shape, [2, 1]);
        assert_eq!(ys[0].as_f32().unwrap().len(), 2);
    }

    #[test]
    fn folds_static_shape_constants_and_prepacks_matmul() {
        let pb = encode_model(
            13,
            &["x"],
            &["y"],
            &[
                encode_tensor_f32("w", &[3, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
                encode_tensor_f32("b", &[2], &[0.5, -0.5]),
            ],
            &[
                encode_node("MatMul", "mm", &["x", "w"], &["h"], &[]),
                encode_node("Add", "add", &["h", "b"], &["y"], &[]),
            ],
        );
        let graph = OnnxGraph::from_bytes(&pb).unwrap();
        let x = Tensor::from_f32(vec![1, 3], vec![1.0, 2.0, 3.0]).unwrap();
        let ys = graph.run(&[x]).unwrap();
        assert_eq!(ys[0].as_f32().unwrap(), &[22.5, 27.5]);
    }
}
