// SPDX-License-Identifier: AGPL-3.0-only

//! Clean-room `#![no_std]` ONNX operator kernels (Opsets 7–21).
//!
//! Covers all linear algebra, normalization, attention, activation, shape,
//! slicing, indexing, and dynamic/static integer quantization operators needed
//! by BERT / MiniLM / XLM-RoBERTa / E5 / BGE-M3 / GTE-Multilingual / Snowflake
//! Arctic / Jina Reranker v2 Transformer graphs and tabular LTR graphs.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::math::{
    ceil_f32, cos_f32, erf_f32, exp_f32, f32_to_f16, floor_f32, ln_f32, pow_f32, round_even_f32,
    sigmoid_f32, sin_f32, sqrt_f32, tanh_f32,
};
use super::proto::NodeProto;
use super::simd::{gemm_f32_f16_nt, gemm_f32_nt, matmul_u8_i8_nt, transpose_2d};
use super::tensor::{
    DType, Tensor, TensorData, binary_f32, binary_generic, broadcast_shape, broadcast_strides,
    checked_numel, normalize_axis, row_major_strides,
};

/// Optional graph-level precomputed constant state passed into operators.
#[derive(Debug, Clone)]
pub enum PackedWeight {
    /// Pre-transposed `[N, K]` F32 matrix (from `[K, N]` constant RHS).
    F32NT { n: usize, k: usize, b_t: Vec<f32> },
    /// Pre-transposed `[N, K]` F16 matrix (from `[K, N]` constant RHS).
    F16NT { n: usize, k: usize, b_t: Vec<u16> },
    /// Pre-transposed `[N, K]` I8 matrix + column sums for `MatMulInteger`.
    I8NT {
        n: usize,
        k: usize,
        b_t: Vec<i8>,
        col_sums: Vec<i32>,
    },
}

/// Evaluate a single ONNX operator node over its resolved input tensors.
pub fn eval_node(
    node: &NodeProto,
    opset: i64,
    inputs: &[Option<&Tensor>],
    packed: Option<&PackedWeight>,
) -> Result<Vec<Tensor>, String> {
    let req = |idx: usize| -> Result<&Tensor, String> {
        inputs
            .get(idx)
            .and_then(|o| *o)
            .ok_or_else(|| format!("op '{}' missing input {idx}", node.op_type))
    };
    let opt = |idx: usize| -> Option<&Tensor> { inputs.get(idx).and_then(|o| *o) };

    let res = match node.op_type.as_str() {
        // --- Constants / Cast / Identity ---
        "Identity" | "Dropout" => vec![req(0)?.clone()],
        "Constant" => eval_constant(node)?,
        "ConstantOfShape" => eval_constant_of_shape(node, req(0)?)?,
        "Cast" => {
            let to = node.attr_i("to", 1) as i32;
            let dtype =
                DType::from_onnx(to).ok_or_else(|| format!("Cast: unsupported target {to}"))?;
            vec![req(0)?.cast(dtype)?]
        }
        "CastLike" => vec![req(0)?.cast(req(1)?.dtype())?],

        // --- Linear algebra & quantization ---
        "MatMul" => vec![eval_matmul(req(0)?, req(1)?, packed)?],
        "Gemm" => vec![eval_gemm(node, req(0)?, req(1)?, opt(2), packed)?],
        "DynamicQuantizeLinear" => eval_dynamic_quantize_linear(req(0)?)?,
        "MatMulInteger" => vec![eval_matmul_integer(
            req(0)?,
            req(1)?,
            opt(2),
            opt(3),
            packed,
        )?],
        "QuantizeLinear" => vec![eval_quantize_linear(node, req(0)?, req(1)?, opt(2))?],
        "DequantizeLinear" => vec![eval_dequantize_linear(node, req(0)?, req(1)?, opt(2))?],
        "QLinearMatMul" => vec![eval_qlinear_matmul(
            req(0)?,
            req(1)?,
            req(2)?,
            req(3)?,
            req(4)?,
            req(5)?,
            req(6)?,
            req(7)?,
            packed,
        )?],

        // --- Binary elementwise arithmetic ---
        "Add" => vec![eval_bin_arith(
            req(0)?,
            req(1)?,
            |x, y| x + y,
            |x, y| x + y,
        )?],
        "Sub" => vec![eval_bin_arith(
            req(0)?,
            req(1)?,
            |x, y| x - y,
            |x, y| x - y,
        )?],
        "Mul" => vec![eval_bin_arith(
            req(0)?,
            req(1)?,
            |x, y| x * y,
            |x, y| x * y,
        )?],
        "Div" => vec![eval_bin_div(req(0)?, req(1)?)?],
        "Pow" => vec![eval_bin_f32_broadcast(req(0)?, req(1)?, pow_f32)?],
        "Max" => {
            let mut cur = req(0)?.clone();
            for i in 1..inputs.len() {
                if let Some(nxt) = opt(i) {
                    cur = eval_bin_arith(&cur, nxt, f32::max, cmp::max)?;
                }
            }
            vec![cur]
        }
        "Min" => {
            let mut cur = req(0)?.clone();
            for i in 1..inputs.len() {
                if let Some(nxt) = opt(i) {
                    cur = eval_bin_arith(&cur, nxt, f32::min, cmp::min)?;
                }
            }
            vec![cur]
        }
        "Mod" => vec![eval_mod(node, req(0)?, req(1)?)?],

        // --- Comparisons & Logical ---
        "Equal" => vec![eval_cmp(
            req(0)?,
            req(1)?,
            |a, b| (a - b).abs() == 0.0,
            |a, b| a == b,
        )?],
        "Less" => vec![eval_cmp(req(0)?, req(1)?, |a, b| a < b, |a, b| a < b)?],
        "LessOrEqual" => vec![eval_cmp(req(0)?, req(1)?, |a, b| a <= b, |a, b| a <= b)?],
        "Greater" => vec![eval_cmp(req(0)?, req(1)?, |a, b| a > b, |a, b| a > b)?],
        "GreaterOrEqual" => vec![eval_cmp(req(0)?, req(1)?, |a, b| a >= b, |a, b| a >= b)?],
        "And" => vec![eval_bool_bin(req(0)?, req(1)?, |a, b| a && b)?],
        "Or" => vec![eval_bool_bin(req(0)?, req(1)?, |a, b| a || b)?],
        "Xor" => vec![eval_bool_bin(req(0)?, req(1)?, |a, b| a ^ b)?],
        "Not" => {
            let b: Vec<bool> = req(0)?.to_bool_vec().into_iter().map(|v| !v).collect();
            vec![Tensor::new(req(0)?.shape.clone(), TensorData::Bool(b))?]
        }

        // --- Unary math & activations ---
        "Relu" => vec![eval_unary_f32(req(0)?, |x| if x > 0.0 { x } else { 0.0 })?],
        "LeakyRelu" => {
            let alpha = node.attr_f("alpha", 0.01);
            vec![eval_unary_f32(req(0)?, |x| {
                if x >= 0.0 { x } else { alpha * x }
            })?]
        }
        "Elu" => {
            let alpha = node.attr_f("alpha", 1.0);
            vec![eval_unary_f32(req(0)?, |x| {
                if x >= 0.0 {
                    x
                } else {
                    alpha * (exp_f32(x) - 1.0)
                }
            })?]
        }
        "Gelu" => {
            let approx = node.attr_s("approximate", "none");
            vec![eval_gelu(req(0)?, approx == "tanh")?]
        }
        "FastGelu" | "QuickGelu" => vec![eval_gelu(req(0)?, true)?],
        "Sigmoid" => vec![eval_unary_f32(req(0)?, sigmoid_f32)?],
        "Silu" | "Swish" => vec![eval_unary_f32(req(0)?, |x| x * sigmoid_f32(x))?],
        "Tanh" => vec![eval_unary_f32(req(0)?, tanh_f32)?],
        "Erf" => vec![eval_unary_f32(req(0)?, erf_f32)?],
        "Exp" => vec![eval_unary_f32(req(0)?, exp_f32)?],
        "Log" => vec![eval_unary_f32(req(0)?, ln_f32)?],
        "Sqrt" => vec![eval_unary_f32(req(0)?, sqrt_f32)?],
        "Reciprocal" => vec![eval_unary_f32(req(0)?, |x| 1.0 / x)?],
        "Neg" => vec![eval_neg(req(0)?)?],
        "Abs" => vec![eval_abs(req(0)?)?],
        "Floor" => vec![eval_unary_f32(req(0)?, floor_f32)?],
        "Ceil" => vec![eval_unary_f32(req(0)?, ceil_f32)?],
        "Round" => vec![eval_unary_f32(req(0)?, round_even_f32)?],
        "Sin" => vec![eval_unary_f32(req(0)?, sin_f32)?],
        "Cos" => vec![eval_unary_f32(req(0)?, cos_f32)?],
        "Clip" => vec![eval_clip(node, req(0)?, opt(1), opt(2))?],
        "IsNaN" => {
            let v: Vec<bool> = req(0)?.to_f32_vec()?.into_iter().map(f32::is_nan).collect();
            vec![Tensor::new(req(0)?.shape.clone(), TensorData::Bool(v))?]
        }
        "IsInf" => {
            let v: Vec<bool> = req(0)?
                .to_f32_vec()?
                .into_iter()
                .map(f32::is_infinite)
                .collect();
            vec![Tensor::new(req(0)?.shape.clone(), TensorData::Bool(v))?]
        }

        // --- Normalization & Softmax ---
        "Softmax" => vec![eval_softmax(node, opset, req(0)?, false)?],
        "LogSoftmax" => vec![eval_softmax(node, opset, req(0)?, true)?],
        "LayerNormalization" => eval_layer_norm(node, req(0)?, req(1)?, opt(2))?,
        "SkipLayerNormalization" => {
            eval_skip_layer_norm(node, req(0)?, req(1)?, req(2)?, req(3)?, opt(4), opt(5))?
        }
        "SimplifiedLayerNormalization" | "RMSNormalization" => {
            vec![eval_rms_norm(node, req(0)?, req(1)?, None)?]
        }
        "SkipSimplifiedLayerNormalization" => {
            vec![eval_skip_rms_norm(node, req(0)?, req(1)?, req(2)?, opt(3))?]
        }

        // --- Reductions & Arg ops ---
        "ReduceMean" => vec![eval_reduce(node, req(0)?, opt(1), ReduceKind::Mean)?],
        "ReduceSum" => vec![eval_reduce(node, req(0)?, opt(1), ReduceKind::Sum)?],
        "ReduceMax" => vec![eval_reduce(node, req(0)?, opt(1), ReduceKind::Max)?],
        "ReduceMin" => vec![eval_reduce(node, req(0)?, opt(1), ReduceKind::Min)?],
        "ReduceProd" => vec![eval_reduce(node, req(0)?, opt(1), ReduceKind::Prod)?],
        "ReduceL2" => vec![eval_reduce(node, req(0)?, opt(1), ReduceKind::L2)?],
        "ArgMax" => vec![eval_argmax(node, req(0)?, true)?],
        "ArgMin" => vec![eval_argmax(node, req(0)?, false)?],
        "CumSum" => vec![eval_cumsum(node, req(0)?, req(1)?)?],

        // --- Shape / Indexing / Structural ---
        "Shape" => vec![eval_shape(node, req(0)?)?],
        "Size" => vec![Tensor::from_i64(Vec::new(), vec![req(0)?.numel() as i64])?],
        "Reshape" => vec![eval_reshape(node, req(0)?, req(1)?)?],
        "Flatten" => vec![eval_flatten(node, req(0)?)?],
        "Transpose" => vec![eval_transpose(node, req(0)?)?],
        "Squeeze" => vec![eval_squeeze(node, req(0)?, opt(1))?],
        "Unsqueeze" => vec![eval_unsqueeze(node, req(0)?, opt(1))?],
        "Gather" => vec![eval_gather(node, req(0)?, req(1)?)?],
        "GatherElements" => vec![eval_gather_elements(node, req(0)?, req(1)?)?],
        "GatherND" => vec![eval_gather_nd(node, req(0)?, req(1)?)?],
        "Slice" => vec![eval_slice(node, inputs)?],
        "Concat" => vec![eval_concat(node, inputs)?],
        "Split" => eval_split(node, req(0)?, opt(1))?,
        "Expand" => vec![eval_expand(req(0)?, req(1)?)?],
        "Tile" => vec![eval_tile(req(0)?, req(1)?)?],
        "Pad" => vec![eval_pad(node, req(0)?, req(1)?, opt(2), opt(3))?],
        "Range" => vec![eval_range(req(0)?, req(1)?, req(2)?)?],
        "Where" => vec![eval_where(req(0)?, req(1)?, req(2)?)?],
        "Trilu" => vec![eval_trilu(node, req(0)?, opt(1))?],
        "NonZero" => vec![eval_nonzero(req(0)?)?],
        "ScatterND" => vec![eval_scatter_nd(req(0)?, req(1)?, req(2)?)?],
        "OneHot" => vec![eval_one_hot(node, req(0)?, req(1)?, req(2)?)?],

        other => return Err(format!("unsupported ONNX operator '{other}'")),
    };
    Ok(res)
}

use core::cmp;

fn wrap_f16_or_f32(orig: DType, shape: Vec<usize>, f32_out: Vec<f32>) -> Result<Tensor, String> {
    if orig == DType::F16 {
        let h: Vec<u16> = f32_out.into_iter().map(f32_to_f16).collect();
        Tensor::new(shape, TensorData::F16(h))
    } else {
        Tensor::from_f32(shape, f32_out)
    }
}

fn eval_constant(node: &NodeProto) -> Result<Vec<Tensor>, String> {
    if let Some(a) = node.attr("value")
        && let Some(t) = &a.t
    {
        return Ok(vec![t.clone()]);
    }
    if let Some(a) = node.attr("value_float")
        && let Some(v) = a.f
    {
        return Ok(vec![Tensor::from_f32(Vec::new(), vec![v])?]);
    }
    if let Some(a) = node.attr("value_int")
        && let Some(v) = a.i
    {
        return Ok(vec![Tensor::from_i64(Vec::new(), vec![v])?]);
    }
    if let Some(a) = node.attr("value_floats") {
        return Ok(vec![Tensor::from_f32(
            vec![a.floats.len()],
            a.floats.clone(),
        )?]);
    }
    if let Some(a) = node.attr("value_ints") {
        return Ok(vec![Tensor::from_i64(vec![a.ints.len()], a.ints.clone())?]);
    }
    Err(String::from("Constant node missing value attribute"))
}

fn eval_constant_of_shape(node: &NodeProto, shape_t: &Tensor) -> Result<Vec<Tensor>, String> {
    let dims_i = shape_t.to_i64_vec()?;
    let mut shape = Vec::with_capacity(dims_i.len());
    for &d in &dims_i {
        if d < 0 {
            return Err(format!("ConstantOfShape: negative dim {d}"));
        }
        shape.push(d as usize);
    }
    let numel = checked_numel(&shape)?;
    let fill = node.attr("value").and_then(|a| a.t.as_ref());
    let tensor = match fill {
        None => Tensor::from_f32(shape, vec![0.0f32; numel])?,
        Some(t) => match &t.data {
            TensorData::F32(v) => Tensor::from_f32(shape, vec![*v.first().unwrap_or(&0.0); numel])?,
            TensorData::F16(v) => Tensor::new(
                shape,
                TensorData::F16(vec![*v.first().unwrap_or(&0); numel]),
            )?,
            TensorData::BF16(v) => Tensor::new(
                shape,
                TensorData::BF16(vec![*v.first().unwrap_or(&0); numel]),
            )?,
            TensorData::F64(v) => Tensor::new(
                shape,
                TensorData::F64(vec![*v.first().unwrap_or(&0.0); numel]),
            )?,
            TensorData::I64(v) => Tensor::from_i64(shape, vec![*v.first().unwrap_or(&0); numel])?,
            TensorData::I32(v) => Tensor::new(
                shape,
                TensorData::I32(vec![*v.first().unwrap_or(&0); numel]),
            )?,
            TensorData::I8(v) => {
                Tensor::new(shape, TensorData::I8(vec![*v.first().unwrap_or(&0); numel]))?
            }
            TensorData::U8(v) => {
                Tensor::new(shape, TensorData::U8(vec![*v.first().unwrap_or(&0); numel]))?
            }
            TensorData::Bool(v) => Tensor::new(
                shape,
                TensorData::Bool(vec![*v.first().unwrap_or(&false); numel]),
            )?,
        },
    };
    Ok(vec![tensor])
}

// --- Linear Algebra & Quantization ---

fn eval_matmul(a: &Tensor, b: &Tensor, packed: Option<&PackedWeight>) -> Result<Tensor, String> {
    let out_dtype = if a.dtype() == DType::F16 && b.dtype() == DType::F16 {
        DType::F16
    } else {
        DType::F32
    };
    let a_ndim = a.ndim();
    let b_ndim = b.ndim();
    if a_ndim == 0 || b_ndim == 0 {
        return Err(String::from("MatMul requires >= 1D inputs"));
    }

    // Fast path: 2D `[M, K] x [K, N]` or flattened batched `[..., M, K] x [K, N]`.
    if b_ndim == 2 {
        let k = a.shape[a_ndim - 1];
        if b.shape[0] != k {
            return Err(format!(
                "MatMul shape mismatch: {:?} x {:?}",
                a.shape, b.shape
            ));
        }
        let n = b.shape[1];
        let m: usize = a.shape[..a_ndim - 1].iter().product();
        let mut out_shape = a.shape[..a_ndim - 1].to_vec();
        out_shape.push(n);

        let a_f32 = a.to_f32_vec()?;
        let mut out = vec![0.0f32; m * n];
        match packed {
            Some(PackedWeight::F32NT { n: pn, k: pk, b_t }) if *pn == n && *pk == k => {
                gemm_f32_nt(m, n, k, &a_f32, b_t, &mut out);
            }
            Some(PackedWeight::F16NT { n: pn, k: pk, b_t }) if *pn == n && *pk == k => {
                gemm_f32_f16_nt(m, n, k, &a_f32, b_t, &mut out);
            }
            _ => {
                let b_f32 = b.to_f32_vec()?;
                let b_t = transpose_2d(k, n, &b_f32);
                gemm_f32_nt(m, n, k, &a_f32, &b_t, &mut out);
            }
        }
        return wrap_f16_or_f32(out_dtype, out_shape, out);
    }

    // General N-D batched MatMul with batch broadcasting.
    let (a_pad_shape, a_squash_front) = if a_ndim == 1 {
        (vec![1usize, a.shape[0]], true)
    } else {
        (a.shape.clone(), false)
    };
    let (b_pad_shape, b_squash_back) = if b_ndim == 1 {
        (vec![b.shape[0], 1usize], true)
    } else {
        (b.shape.clone(), false)
    };

    let m = a_pad_shape[a_pad_shape.len() - 2];
    let k = a_pad_shape[a_pad_shape.len() - 1];
    let k_b = b_pad_shape[b_pad_shape.len() - 2];
    let n = b_pad_shape[b_pad_shape.len() - 1];
    if k != k_b {
        return Err(format!("MatMul k mismatch: {k} vs {k_b}"));
    }

    let a_batch = &a_pad_shape[..a_pad_shape.len() - 2];
    let b_batch = &b_pad_shape[..b_pad_shape.len() - 2];
    let batch_shape = broadcast_shape(a_batch, b_batch)?;
    let batch_count = checked_numel(&batch_shape)?;

    let a_f32 = a.to_f32_vec()?;
    let b_f32 = b.to_f32_vec()?;
    let a_mat_stride = m * k;
    let b_mat_stride = k * n;
    let c_mat_stride = m * n;

    let mut out = vec![0.0f32; batch_count * c_mat_stride];
    let sa = broadcast_strides(a_batch, &batch_shape);
    let sb = broadcast_strides(b_batch, &batch_shape);
    let rank = batch_shape.len();
    let mut coords = vec![0usize; rank];
    let mut ia = 0usize;
    let mut ib = 0usize;

    for bi in 0..batch_count {
        let a_slice = &a_f32[ia * a_mat_stride..(ia + 1) * a_mat_stride];
        let b_slice = &b_f32[ib * b_mat_stride..(ib + 1) * b_mat_stride];
        let b_t = transpose_2d(k, n, b_slice);
        let c_slice = &mut out[bi * c_mat_stride..(bi + 1) * c_mat_stride];
        gemm_f32_nt(m, n, k, a_slice, &b_t, c_slice);

        for d in (0..rank).rev() {
            coords[d] += 1;
            if coords[d] < batch_shape[d] {
                ia += sa[d];
                ib += sb[d];
                break;
            }
            ia -= (coords[d] - 1) * sa[d];
            ib -= (coords[d] - 1) * sb[d];
            coords[d] = 0;
        }
    }

    let mut out_shape = batch_shape;
    if !a_squash_front {
        out_shape.push(m);
    }
    if !b_squash_back {
        out_shape.push(n);
    }
    wrap_f16_or_f32(out_dtype, out_shape, out)
}

fn eval_gemm(
    node: &NodeProto,
    a: &Tensor,
    b: &Tensor,
    c: Option<&Tensor>,
    packed: Option<&PackedWeight>,
) -> Result<Tensor, String> {
    if a.ndim() != 2 || b.ndim() != 2 {
        return Err(format!(
            "Gemm requires 2D inputs, got {:?} x {:?}",
            a.shape, b.shape
        ));
    }
    let alpha = node.attr_f("alpha", 1.0);
    let beta = node.attr_f("beta", 1.0);
    let trans_a = node.attr_i("transA", 0) != 0;
    let trans_b = node.attr_i("transB", 0) != 0;

    let (m, k) = if trans_a {
        (a.shape[1], a.shape[0])
    } else {
        (a.shape[0], a.shape[1])
    };
    let (k_b, n) = if trans_b {
        (b.shape[1], b.shape[0])
    } else {
        (b.shape[0], b.shape[1])
    };
    if k != k_b {
        return Err(format!("Gemm k mismatch: {k} vs {k_b}"));
    }

    let a_raw = a.to_f32_vec()?;
    let a_mat = if trans_a {
        transpose_2d(a.shape[0], a.shape[1], &a_raw)
    } else {
        a_raw
    };

    let mut out = vec![0.0f32; m * n];
    if let Some(PackedWeight::F32NT { n: pn, k: pk, b_t }) = packed
        && *pn == n
        && *pk == k
    {
        gemm_f32_nt(m, n, k, &a_mat, b_t, &mut out);
    } else {
        let b_raw = b.to_f32_vec()?;
        let b_t = if trans_b {
            b_raw
        } else {
            transpose_2d(k, n, &b_raw)
        };
        gemm_f32_nt(m, n, k, &a_mat, &b_t, &mut out);
    }

    if (alpha - 1.0).abs() > 0.0 {
        for v in &mut out {
            *v *= alpha;
        }
    }
    if let Some(ct) = c
        && beta != 0.0
    {
        let cf = ct.to_f32_vec()?;
        let (_, added) = binary_f32(&out, &[m, n], &cf, &ct.shape, |acc, bias| acc + beta * bias)?;
        out = added;
    }
    wrap_f16_or_f32(a.dtype(), vec![m, n], out)
}

fn eval_dynamic_quantize_linear(x: &Tensor) -> Result<Vec<Tensor>, String> {
    let xf = x.to_f32_vec()?;
    let mut min_v = 0.0f32;
    let mut max_v = 0.0f32;
    for &v in &xf {
        if v < min_v {
            min_v = v;
        }
        if v > max_v {
            max_v = v;
        }
    }
    let scale = (max_v - min_v) / 255.0;
    let inv_scale = if scale > 0.0 { 1.0 / scale } else { 0.0 };
    let zp_f = round_even_f32((-min_v) * inv_scale).clamp(0.0, 255.0);
    let zp = zp_f as u8;

    let y: Vec<u8> = xf
        .iter()
        .map(|&v| {
            let q = round_even_f32(v * inv_scale) + zp_f;
            q.clamp(0.0, 255.0) as u8
        })
        .collect();
    Ok(vec![
        Tensor::new(x.shape.clone(), TensorData::U8(y))?,
        Tensor::from_f32(Vec::new(), vec![scale])?,
        Tensor::new(Vec::new(), TensorData::U8(vec![zp]))?,
    ])
}

fn read_zp_vec(t: Option<&Tensor>) -> Result<Vec<i32>, String> {
    let Some(t) = t else {
        return Ok(Vec::new());
    };
    Ok(t.to_i64_vec()?.into_iter().map(|v| v as i32).collect())
}

fn eval_matmul_integer(
    a: &Tensor,
    b: &Tensor,
    a_zp_t: Option<&Tensor>,
    b_zp_t: Option<&Tensor>,
    packed: Option<&PackedWeight>,
) -> Result<Tensor, String> {
    if b.ndim() != 2 || a.ndim() == 0 {
        return Err(format!(
            "MatMulInteger expects 2D B and >=1D A, got {:?} x {:?}",
            a.shape, b.shape
        ));
    }
    let k = *a.shape.last().unwrap();
    if b.shape[0] != k {
        return Err(format!(
            "MatMulInteger k mismatch: {:?} x {:?}",
            a.shape, b.shape
        ));
    }
    let n = b.shape[1];
    let m: usize = a.shape[..a.ndim() - 1].iter().product();
    let mut out_shape = a.shape[..a.ndim() - 1].to_vec();
    out_shape.push(n);

    let a_zp = read_zp_vec(a_zp_t)?;
    let b_zp = read_zp_vec(b_zp_t)?;
    let a_zp_scalar = a_zp.first().copied().unwrap_or(0);

    // Hot path: U8 activations x pre-packed I8 weights (all Xenova/onnx-community INT8 transformers).
    if let TensorData::U8(au8) = &a.data
        && a_zp.len() <= 1
    {
        if let Some(PackedWeight::I8NT {
            n: pn,
            k: pk,
            b_t,
            col_sums,
        }) = packed
            && *pn == n
            && *pk == k
        {
            let mut out = vec![0i32; m * n];
            matmul_u8_i8_nt(
                m,
                n,
                k,
                au8,
                a_zp_scalar as u8,
                b_t,
                &b_zp,
                Some(col_sums),
                &mut out,
            );
            return Tensor::new(out_shape, TensorData::I32(out));
        }
        if let TensorData::I8(bi8) = &b.data {
            let b_t = transpose_2d(k, n, bi8);
            let mut out = vec![0i32; m * n];
            matmul_u8_i8_nt(m, n, k, au8, a_zp_scalar as u8, &b_t, &b_zp, None, &mut out);
            return Tensor::new(out_shape, TensorData::I32(out));
        }
    }

    // General signed/unsigned MatMulInteger fallback.
    let a_vals: Vec<i32> = a.to_i64_vec()?.into_iter().map(|v| v as i32).collect();
    let b_vals: Vec<i32> = b.to_i64_vec()?.into_iter().map(|v| v as i32).collect();
    let b_t = transpose_2d(k, n, &b_vals);
    let mut out = vec![0i32; m * n];
    for r in 0..m {
        let az = match a_zp.len() {
            0 => 0,
            1 => a_zp[0],
            _ => a_zp[r],
        };
        let ar = &a_vals[r * k..(r + 1) * k];
        for c in 0..n {
            let bz = match b_zp.len() {
                0 => 0,
                1 => b_zp[0],
                _ => b_zp[c],
            };
            let bc = &b_t[c * k..(c + 1) * k];
            let mut acc = 0i32;
            for (&x, &y) in ar.iter().zip(bc.iter()) {
                acc += (x - az) * (y - bz);
            }
            out[r * n + c] = acc;
        }
    }
    Tensor::new(out_shape, TensorData::I32(out))
}

fn eval_quantize_linear(
    _node: &NodeProto,
    x: &Tensor,
    scale: &Tensor,
    zp: Option<&Tensor>,
) -> Result<Tensor, String> {
    let xf = x.to_f32_vec()?;
    let sf = scale.to_f32_vec()?;
    let target_dtype = zp.map(|z| z.dtype()).unwrap_or(DType::U8);
    let zf = match zp {
        Some(z) => z.to_f32_vec()?,
        None => vec![0.0f32],
    };
    let mut out_f = Vec::with_capacity(xf.len());
    for i in 0..xf.len() {
        let s = if sf.len() == 1 {
            sf[0]
        } else {
            sf[i % sf.len()]
        };
        let z = if zf.len() == 1 {
            zf[0]
        } else {
            zf[i % zf.len()]
        };
        out_f.push(round_even_f32(xf[i] / s) + z);
    }
    match target_dtype {
        DType::I8 => Tensor::new(
            x.shape.clone(),
            TensorData::I8(
                out_f
                    .into_iter()
                    .map(|v| v.clamp(-128.0, 127.0) as i8)
                    .collect(),
            ),
        ),
        _ => Tensor::new(
            x.shape.clone(),
            TensorData::U8(
                out_f
                    .into_iter()
                    .map(|v| v.clamp(0.0, 255.0) as u8)
                    .collect(),
            ),
        ),
    }
}

fn eval_dequantize_linear(
    node: &NodeProto,
    x: &Tensor,
    scale: &Tensor,
    zp: Option<&Tensor>,
) -> Result<Tensor, String> {
    let xf = x.to_f32_vec()?;
    let sf = scale.to_f32_vec()?;
    let zf = match zp {
        Some(z) => z.to_f32_vec()?,
        None => vec![0.0f32],
    };
    let axis = normalize_axis(node.attr_i("axis", 1), x.ndim().max(1)).unwrap_or(0);
    let per_axis = sf.len() > 1 && sf.len() == x.shape.get(axis).copied().unwrap_or(0);
    let axis_stride: usize = if per_axis {
        x.shape[axis + 1..].iter().product::<usize>().max(1)
    } else {
        1
    };
    let axis_dim = sf.len().max(1);

    let mut out = Vec::with_capacity(xf.len());
    for (i, &xv) in xf.iter().enumerate() {
        let idx = if per_axis {
            (i / axis_stride) % axis_dim
        } else {
            0
        };
        let s = if sf.len() == 1 { sf[0] } else { sf[idx] };
        let z = if zf.len() == 1 {
            zf[0]
        } else if per_axis {
            zf[idx]
        } else {
            zf[0]
        };
        out.push((xv - z) * s);
    }
    Tensor::from_f32(x.shape.clone(), out)
}

#[allow(clippy::too_many_arguments)]
fn eval_qlinear_matmul(
    a: &Tensor,
    a_scale: &Tensor,
    a_zp: &Tensor,
    b: &Tensor,
    b_scale: &Tensor,
    b_zp: &Tensor,
    y_scale: &Tensor,
    y_zp: &Tensor,
    packed: Option<&PackedWeight>,
) -> Result<Tensor, String> {
    let int_prod = eval_matmul_integer(a, b, Some(a_zp), Some(b_zp), packed)?;
    let sa = a_scale.to_f32_vec()?[0];
    let sb = b_scale.to_f32_vec()?;
    let sy = y_scale.to_f32_vec()?[0];
    let zy = y_zp.to_i64_vec()?[0] as f32;
    let iv = int_prod.to_i64_vec()?;
    let n = *b.shape.last().unwrap_or(&1);
    let out_f: Vec<f32> = iv
        .iter()
        .enumerate()
        .map(|(i, &acc)| {
            let s_b = if sb.len() == 1 { sb[0] } else { sb[i % n] };
            round_even_f32((acc as f32) * (sa * s_b / sy)) + zy
        })
        .collect();
    match y_zp.dtype() {
        DType::I8 => Tensor::new(
            int_prod.shape,
            TensorData::I8(
                out_f
                    .into_iter()
                    .map(|v| v.clamp(-128.0, 127.0) as i8)
                    .collect(),
            ),
        ),
        _ => Tensor::new(
            int_prod.shape,
            TensorData::U8(
                out_f
                    .into_iter()
                    .map(|v| v.clamp(0.0, 255.0) as u8)
                    .collect(),
            ),
        ),
    }
}

// --- Arithmetic, Comparison & Logical ---

fn promote_numeric(a: DType, b: DType) -> DType {
    match (a, b) {
        (DType::F64, _) | (_, DType::F64) => DType::F64,
        (DType::F32, _) | (_, DType::F32) => DType::F32,
        (DType::F16, _) | (_, DType::F16) => DType::F16,
        (DType::BF16, _) | (_, DType::BF16) => DType::BF16,
        (DType::I64, _) | (_, DType::I64) => DType::I64,
        _ => DType::I32,
    }
}

fn eval_bin_arith<FF: Fn(f32, f32) -> f32, FI: Fn(i64, i64) -> i64>(
    a: &Tensor,
    b: &Tensor,
    op_f: FF,
    op_i: FI,
) -> Result<Tensor, String> {
    let target = promote_numeric(a.dtype(), b.dtype());
    match target {
        DType::I64 => {
            let (av, bv) = (a.to_i64_vec()?, b.to_i64_vec()?);
            let (shape, out) = binary_generic(&av, &a.shape, &bv, &b.shape, op_i)?;
            Tensor::from_i64(shape, out)
        }
        DType::I32 => {
            let (av, bv) = (a.to_i64_vec()?, b.to_i64_vec()?);
            let (shape, out) = binary_generic(&av, &a.shape, &bv, &b.shape, op_i)?;
            Tensor::new(
                shape,
                TensorData::I32(out.into_iter().map(|v| v as i32).collect()),
            )
        }
        orig => {
            let (av, bv) = (a.to_f32_vec()?, b.to_f32_vec()?);
            let (shape, out) = binary_f32(&av, &a.shape, &bv, &b.shape, op_f)?;
            wrap_f16_or_f32(orig, shape, out)
        }
    }
}

fn eval_bin_div(a: &Tensor, b: &Tensor) -> Result<Tensor, String> {
    let target = promote_numeric(a.dtype(), b.dtype());
    match target {
        DType::I64 | DType::I32 => {
            let (av, bv) = (a.to_i64_vec()?, b.to_i64_vec()?);
            let (shape, out) =
                binary_generic(
                    &av,
                    &a.shape,
                    &bv,
                    &b.shape,
                    |x, y| if y == 0 { 0 } else { x / y },
                )?;
            if target == DType::I32 {
                Tensor::new(
                    shape,
                    TensorData::I32(out.into_iter().map(|v| v as i32).collect()),
                )
            } else {
                Tensor::from_i64(shape, out)
            }
        }
        orig => {
            let (av, bv) = (a.to_f32_vec()?, b.to_f32_vec()?);
            let (shape, out) = binary_f32(&av, &a.shape, &bv, &b.shape, |x, y| x / y)?;
            wrap_f16_or_f32(orig, shape, out)
        }
    }
}

fn eval_bin_f32_broadcast<FF: Fn(f32, f32) -> f32>(
    a: &Tensor,
    b: &Tensor,
    op_f: FF,
) -> Result<Tensor, String> {
    let (av, bv) = (a.to_f32_vec()?, b.to_f32_vec()?);
    let (shape, out) = binary_f32(&av, &a.shape, &bv, &b.shape, op_f)?;
    wrap_f16_or_f32(a.dtype(), shape, out)
}

fn eval_mod(node: &NodeProto, a: &Tensor, b: &Tensor) -> Result<Tensor, String> {
    let fmod = node.attr_i("fmod", 0) != 0;
    let target = promote_numeric(a.dtype(), b.dtype());
    if matches!(target, DType::I64 | DType::I32) && !fmod {
        let (av, bv) = (a.to_i64_vec()?, b.to_i64_vec()?);
        let (shape, out) = binary_generic(&av, &a.shape, &bv, &b.shape, |x, y| {
            if y == 0 { 0 } else { x.rem_euclid(y) }
        })?;
        Tensor::from_i64(shape, out)
    } else {
        let (av, bv) = (a.to_f32_vec()?, b.to_f32_vec()?);
        let (shape, out) = binary_f32(&av, &a.shape, &bv, &b.shape, |x, y| x % y)?;
        wrap_f16_or_f32(target, shape, out)
    }
}

fn eval_cmp<FF: Fn(f32, f32) -> bool, FI: Fn(i64, i64) -> bool>(
    a: &Tensor,
    b: &Tensor,
    op_f: FF,
    op_i: FI,
) -> Result<Tensor, String> {
    let target = promote_numeric(a.dtype(), b.dtype());
    let (shape, out) = if matches!(target, DType::I64 | DType::I32) {
        let (av, bv) = (a.to_i64_vec()?, b.to_i64_vec()?);
        binary_generic(&av, &a.shape, &bv, &b.shape, op_i)?
    } else {
        let (av, bv) = (a.to_f32_vec()?, b.to_f32_vec()?);
        binary_generic(&av, &a.shape, &bv, &b.shape, op_f)?
    };
    Tensor::new(shape, TensorData::Bool(out))
}

fn eval_bool_bin<F: Fn(bool, bool) -> bool>(
    a: &Tensor,
    b: &Tensor,
    op: F,
) -> Result<Tensor, String> {
    let (av, bv) = (a.to_bool_vec(), b.to_bool_vec());
    let (shape, out) = binary_generic(&av, &a.shape, &bv, &b.shape, op)?;
    Tensor::new(shape, TensorData::Bool(out))
}

// --- Unary Math ---

fn eval_unary_f32<F: Fn(f32) -> f32>(a: &Tensor, op: F) -> Result<Tensor, String> {
    let out: Vec<f32> = a.to_f32_vec()?.into_iter().map(op).collect();
    wrap_f16_or_f32(a.dtype(), a.shape.clone(), out)
}

fn eval_gelu(a: &Tensor, tanh_approx: bool) -> Result<Tensor, String> {
    const INV_SQRT_2: f32 = core::f32::consts::FRAC_1_SQRT_2;
    const SQRT_2_OVER_PI: f32 = 0.797_884_6;
    let out: Vec<f32> = if tanh_approx {
        a.to_f32_vec()?
            .into_iter()
            .map(|x| {
                let inner = SQRT_2_OVER_PI * (x + 0.044_715 * x * x * x);
                0.5 * x * (1.0 + tanh_f32(inner))
            })
            .collect()
    } else {
        a.to_f32_vec()?
            .into_iter()
            .map(|x| 0.5 * x * (1.0 + erf_f32(x * INV_SQRT_2)))
            .collect()
    };
    wrap_f16_or_f32(a.dtype(), a.shape.clone(), out)
}

fn eval_neg(a: &Tensor) -> Result<Tensor, String> {
    match &a.data {
        TensorData::I64(v) => Tensor::from_i64(a.shape.clone(), v.iter().map(|&x| -x).collect()),
        TensorData::I32(v) => Tensor::new(
            a.shape.clone(),
            TensorData::I32(v.iter().map(|&x| -x).collect()),
        ),
        _ => eval_unary_f32(a, |x| -x),
    }
}

fn eval_abs(a: &Tensor) -> Result<Tensor, String> {
    match &a.data {
        TensorData::I64(v) => {
            Tensor::from_i64(a.shape.clone(), v.iter().map(|&x| x.abs()).collect())
        }
        TensorData::I32(v) => Tensor::new(
            a.shape.clone(),
            TensorData::I32(v.iter().map(|&x| x.abs()).collect()),
        ),
        _ => eval_unary_f32(a, f32::abs),
    }
}

fn eval_clip(
    node: &NodeProto,
    x: &Tensor,
    min_t: Option<&Tensor>,
    max_t: Option<&Tensor>,
) -> Result<Tensor, String> {
    let min_v = match min_t {
        Some(t) => t.to_f32_vec()?[0],
        None => node.attr_f("min", f32::NEG_INFINITY),
    };
    let max_v = match max_t {
        Some(t) => t.to_f32_vec()?[0],
        None => node.attr_f("max", f32::INFINITY),
    };
    eval_unary_f32(x, |v| v.clamp(min_v, max_v))
}

// --- Normalization & Softmax ---

fn eval_softmax(node: &NodeProto, opset: i64, x: &Tensor, is_log: bool) -> Result<Tensor, String> {
    let ndim = x.ndim();
    if ndim == 0 {
        return Tensor::from_f32(Vec::new(), vec![0.0]);
    }
    let default_axis = if opset >= 13 { -1 } else { 1 };
    let axis = normalize_axis(node.attr_i("axis", default_axis), ndim)?;
    let xf = x.to_f32_vec()?;
    let mut out = vec![0.0f32; xf.len()];

    if opset < 13 && axis != ndim - 1 {
        // Legacy opset < 13 flattens [0..axis) x [axis..ndim).
        let outer: usize = x.shape[..axis].iter().product();
        let inner: usize = x.shape[axis..].iter().product();
        for o in 0..outer {
            softmax_row(
                &xf[o * inner..(o + 1) * inner],
                &mut out[o * inner..(o + 1) * inner],
                is_log,
            );
        }
        return wrap_f16_or_f32(x.dtype(), x.shape.clone(), out);
    }

    if axis == ndim - 1 {
        let row_len = x.shape[axis];
        if row_len == 0 {
            return wrap_f16_or_f32(x.dtype(), x.shape.clone(), out);
        }
        for (src, dst) in xf.chunks_exact(row_len).zip(out.chunks_exact_mut(row_len)) {
            softmax_row(src, dst, is_log);
        }
    } else {
        let outer: usize = x.shape[..axis].iter().product();
        let dim = x.shape[axis];
        let inner: usize = x.shape[axis + 1..].iter().product();
        let mut col_src = vec![0.0f32; dim];
        let mut col_dst = vec![0.0f32; dim];
        for o in 0..outer {
            for inn in 0..inner {
                for a in 0..dim {
                    col_src[a] = xf[(o * dim + a) * inner + inn];
                }
                softmax_row(&col_src, &mut col_dst, is_log);
                for a in 0..dim {
                    out[(o * dim + a) * inner + inn] = col_dst[a];
                }
            }
        }
    }
    wrap_f16_or_f32(x.dtype(), x.shape.clone(), out)
}

#[inline]
fn softmax_row(src: &[f32], dst: &mut [f32], is_log: bool) {
    let mut max_v = f32::NEG_INFINITY;
    for &v in src {
        if v > max_v {
            max_v = v;
        }
    }
    if !max_v.is_finite() {
        max_v = 0.0;
    }
    let mut sum = 0.0f32;
    for (&s, d) in src.iter().zip(dst.iter_mut()) {
        let e = exp_f32(s - max_v);
        *d = e;
        sum += e;
    }
    if is_log {
        let log_sum = ln_f32(sum.max(1e-30));
        for (&s, d) in src.iter().zip(dst.iter_mut()) {
            *d = (s - max_v) - log_sum;
        }
    } else if sum > 0.0 {
        let inv = 1.0 / sum;
        for d in dst.iter_mut() {
            *d *= inv;
        }
    }
}

fn eval_layer_norm(
    node: &NodeProto,
    x: &Tensor,
    scale: &Tensor,
    bias: Option<&Tensor>,
) -> Result<Vec<Tensor>, String> {
    let eps = node.attr_f("epsilon", 1e-5);
    let axis = normalize_axis(node.attr_i("axis", -1), x.ndim())?;
    let norm_size: usize = x.shape[axis..].iter().product();
    if norm_size == 0 {
        return Ok(vec![x.clone()]);
    }
    let xf = x.to_f32_vec()?;
    let sf = scale.to_f32_vec()?;
    let bf = bias.map(|t| t.to_f32_vec()).transpose()?;

    let out = layer_norm_buf(&xf, &sf, bf.as_deref(), norm_size, eps)?;
    Ok(vec![wrap_f16_or_f32(x.dtype(), x.shape.clone(), out)?])
}

fn eval_skip_layer_norm(
    node: &NodeProto,
    input: &Tensor,
    skip: &Tensor,
    gamma: &Tensor,
    beta: &Tensor,
    bias: Option<&Tensor>,
    add_res: Option<&Tensor>,
) -> Result<Vec<Tensor>, String> {
    let eps = node.attr_f("epsilon", 1e-12);
    let mut sum_t = eval_bin_arith(input, skip, |x, y| x + y, |x, y| x + y)?;
    if let Some(b) = bias {
        sum_t = eval_bin_arith(&sum_t, b, |x, y| x + y, |x, y| x + y)?;
    }
    if let Some(r) = add_res {
        sum_t = eval_bin_arith(&sum_t, r, |x, y| x + y, |x, y| x + y)?;
    }
    let norm_size = *sum_t.shape.last().unwrap_or(&1);
    let xf = sum_t.to_f32_vec()?;
    let sf = gamma.to_f32_vec()?;
    let bf = beta.to_f32_vec()?;
    let out = layer_norm_buf(&xf, &sf, Some(&bf), norm_size, eps)?;
    Ok(vec![
        wrap_f16_or_f32(input.dtype(), sum_t.shape.clone(), out)?,
        sum_t,
    ])
}

fn layer_norm_buf(
    xf: &[f32],
    sf: &[f32],
    bf: Option<&[f32]>,
    norm_size: usize,
    eps: f32,
) -> Result<Vec<f32>, String> {
    let mut out = vec![0.0f32; xf.len()];
    let inv_n = 1.0f64 / (norm_size as f64);
    for (row, dst) in xf
        .chunks_exact(norm_size)
        .zip(out.chunks_exact_mut(norm_size))
    {
        let mut mean = 0.0f64;
        for &v in row {
            mean += f64::from(v);
        }
        mean *= inv_n;

        let mut var = 0.0f64;
        for &v in row {
            let d = f64::from(v) - mean;
            var += d * d;
        }
        var *= inv_n;
        let inv_std = 1.0 / sqrt_f32((var as f32) + eps);
        let mean32 = mean as f32;

        for j in 0..norm_size {
            let g = sf[j % sf.len()];
            let b = bf.map_or(0.0, |bs| bs[j % bs.len()]);
            dst[j] = ((row[j] - mean32) * inv_std) * g + b;
        }
    }
    Ok(out)
}

fn eval_rms_norm(
    node: &NodeProto,
    x: &Tensor,
    scale: &Tensor,
    bias: Option<&Tensor>,
) -> Result<Tensor, String> {
    let eps = node.attr_f("epsilon", 1e-5);
    let axis = normalize_axis(node.attr_i("axis", -1), x.ndim())?;
    let norm_size: usize = x.shape[axis..].iter().product();
    let xf = x.to_f32_vec()?;
    let sf = scale.to_f32_vec()?;
    let bf = bias.map(|t| t.to_f32_vec()).transpose()?;
    let mut out = vec![0.0f32; xf.len()];
    let inv_n = 1.0f64 / (norm_size.max(1) as f64);

    for (row, dst) in xf
        .chunks_exact(norm_size)
        .zip(out.chunks_exact_mut(norm_size))
    {
        let mut sq = 0.0f64;
        for &v in row {
            let fd = f64::from(v);
            sq += fd * fd;
        }
        let inv_rms = 1.0 / sqrt_f32(((sq * inv_n) as f32) + eps);
        for j in 0..norm_size {
            let g = sf[j % sf.len()];
            let b = bf.as_deref().map_or(0.0, |bs| bs[j % bs.len()]);
            dst[j] = row[j] * inv_rms * g + b;
        }
    }
    wrap_f16_or_f32(x.dtype(), x.shape.clone(), out)
}

fn eval_skip_rms_norm(
    node: &NodeProto,
    input: &Tensor,
    skip: &Tensor,
    gamma: &Tensor,
    bias: Option<&Tensor>,
) -> Result<Tensor, String> {
    let mut sum_t = eval_bin_arith(input, skip, |x, y| x + y, |x, y| x + y)?;
    if let Some(b) = bias {
        sum_t = eval_bin_arith(&sum_t, b, |x, y| x + y, |x, y| x + y)?;
    }
    eval_rms_norm(node, &sum_t, gamma, None)
}

// --- Reductions ---

#[derive(Clone, Copy)]
enum ReduceKind {
    Mean,
    Sum,
    Max,
    Min,
    Prod,
    L2,
}

fn eval_reduce(
    node: &NodeProto,
    x: &Tensor,
    axes_t: Option<&Tensor>,
    kind: ReduceKind,
) -> Result<Tensor, String> {
    let keepdims = node.attr_i("keepdims", 1) != 0;
    let noop_empty = node.attr_i("noop_with_empty_axes", 0) != 0;
    let ndim = x.ndim();

    let raw_axes: Option<Vec<i64>> = if let Some(t) = axes_t {
        Some(t.to_i64_vec()?)
    } else {
        node.attr("axes").map(|a| a.ints.clone())
    };

    let mut reduce_axis = vec![false; ndim];
    match raw_axes {
        Some(ref v) if v.is_empty() && noop_empty => return Ok(x.clone()),
        Some(ref v) if !v.is_empty() => {
            for &ax in v {
                reduce_axis[normalize_axis(ax, ndim)?] = true;
            }
        }
        _ => reduce_axis.fill(true),
    }

    let mut out_shape = Vec::new();
    let mut kept_axes = Vec::new();
    let mut reduced_count = 1usize;
    for (i, &d) in x.shape.iter().enumerate() {
        if reduce_axis[i] {
            reduced_count *= d;
            if keepdims {
                out_shape.push(1);
            }
        } else {
            out_shape.push(d);
            kept_axes.push(i);
        }
    }

    let out_numel = checked_numel(&out_shape)?;
    if reduced_count == 0 {
        return wrap_f16_or_f32(x.dtype(), out_shape, vec![0.0f32; out_numel]);
    }

    let is_int = matches!(x.dtype(), DType::I64 | DType::I32);
    if is_int
        && matches!(
            kind,
            ReduceKind::Sum | ReduceKind::Max | ReduceKind::Min | ReduceKind::Prod
        )
    {
        let xi = x.to_i64_vec()?;
        let init = match kind {
            ReduceKind::Sum => 0i64,
            ReduceKind::Prod => 1i64,
            ReduceKind::Max => i64::MIN,
            ReduceKind::Min => i64::MAX,
            _ => 0,
        };
        let mut acc = vec![init; out_numel];
        let in_strides = row_major_strides(&x.shape);
        let kept_out_strides: Vec<usize> = {
            let full = row_major_strides(&x.shape);
            let _ = full;
            let mut s = vec![1usize; kept_axes.len()];
            let mut p = 1usize;
            for i in (0..kept_axes.len()).rev() {
                s[i] = p;
                p *= x.shape[kept_axes[i]];
            }
            s
        };
        let mut coords = vec![0usize; ndim];
        for &val in &xi {
            let mut out_idx = 0usize;
            for (ki, &ax) in kept_axes.iter().enumerate() {
                out_idx += coords[ax] * kept_out_strides[ki];
            }
            match kind {
                ReduceKind::Sum => acc[out_idx] += val,
                ReduceKind::Prod => acc[out_idx] *= val,
                ReduceKind::Max if val > acc[out_idx] => acc[out_idx] = val,
                ReduceKind::Min if val < acc[out_idx] => acc[out_idx] = val,
                _ => {}
            }
            for d in (0..ndim).rev() {
                coords[d] += 1;
                if coords[d] < x.shape[d] {
                    break;
                }
                coords[d] = 0;
            }
            let _ = &in_strides;
        }
        return if x.dtype() == DType::I32 {
            Tensor::new(
                out_shape,
                TensorData::I32(acc.into_iter().map(|v| v as i32).collect()),
            )
        } else {
            Tensor::from_i64(out_shape, acc)
        };
    }

    let xf = x.to_f32_vec()?;
    let init = match kind {
        ReduceKind::Mean | ReduceKind::Sum | ReduceKind::L2 => 0.0f64,
        ReduceKind::Prod => 1.0f64,
        ReduceKind::Max => f64::NEG_INFINITY,
        ReduceKind::Min => f64::INFINITY,
    };
    let mut acc = vec![init; out_numel];
    let mut kept_out_strides = vec![1usize; kept_axes.len()];
    {
        let mut p = 1usize;
        for i in (0..kept_axes.len()).rev() {
            kept_out_strides[i] = p;
            p *= x.shape[kept_axes[i]];
        }
    }
    let mut coords = vec![0usize; ndim];
    for &val in &xf {
        let mut out_idx = 0usize;
        for (ki, &ax) in kept_axes.iter().enumerate() {
            out_idx += coords[ax] * kept_out_strides[ki];
        }
        let vd = f64::from(val);
        match kind {
            ReduceKind::Sum | ReduceKind::Mean => acc[out_idx] += vd,
            ReduceKind::L2 => acc[out_idx] += vd * vd,
            ReduceKind::Prod => acc[out_idx] *= vd,
            ReduceKind::Max => {
                if vd > acc[out_idx] {
                    acc[out_idx] = vd;
                }
            }
            ReduceKind::Min => {
                if vd < acc[out_idx] {
                    acc[out_idx] = vd;
                }
            }
        }
        for d in (0..ndim).rev() {
            coords[d] += 1;
            if coords[d] < x.shape[d] {
                break;
            }
            coords[d] = 0;
        }
    }

    let out_f: Vec<f32> = match kind {
        ReduceKind::Mean => {
            let inv = 1.0 / (reduced_count as f64);
            acc.into_iter().map(|v| (v * inv) as f32).collect()
        }
        ReduceKind::L2 => acc.into_iter().map(|v| sqrt_f32(v as f32)).collect(),
        _ => acc.into_iter().map(|v| v as f32).collect(),
    };
    wrap_f16_or_f32(x.dtype(), out_shape, out_f)
}

fn eval_argmax(node: &NodeProto, x: &Tensor, is_max: bool) -> Result<Tensor, String> {
    let ndim = x.ndim();
    let axis = normalize_axis(node.attr_i("axis", 0), ndim)?;
    let keepdims = node.attr_i("keepdims", 1) != 0;
    let select_last = node.attr_i("select_last_index", 0) != 0;

    let mut out_shape = Vec::new();
    for (i, &d) in x.shape.iter().enumerate() {
        if i == axis {
            if keepdims {
                out_shape.push(1);
            }
        } else {
            out_shape.push(d);
        }
    }

    let xf = x.to_f32_vec()?;
    let outer: usize = x.shape[..axis].iter().product();
    let dim = x.shape[axis];
    let inner: usize = x.shape[axis + 1..].iter().product();
    let mut out = Vec::with_capacity(outer * inner);

    for o in 0..outer {
        for inn in 0..inner {
            let mut best_idx = 0usize;
            let mut best_val = xf[o * dim * inner + inn];
            for d in 1..dim {
                let v = xf[(o * dim + d) * inner + inn];
                let better = if is_max {
                    v > best_val || (select_last && v == best_val)
                } else {
                    v < best_val || (select_last && v == best_val)
                };
                if better {
                    best_val = v;
                    best_idx = d;
                }
            }
            out.push(best_idx as i64);
        }
    }
    Tensor::from_i64(out_shape, out)
}

fn eval_cumsum(node: &NodeProto, x: &Tensor, axis_t: &Tensor) -> Result<Tensor, String> {
    let axis_i = axis_t.to_i64_vec()?[0];
    let axis = normalize_axis(axis_i, x.ndim())?;
    let exclusive = node.attr_i("exclusive", 0) != 0;
    let reverse = node.attr_i("reverse", 0) != 0;
    let outer: usize = x.shape[..axis].iter().product();
    let dim = x.shape[axis];
    let inner: usize = x.shape[axis + 1..].iter().product();

    if matches!(x.dtype(), DType::I64 | DType::I32) {
        let xi = x.to_i64_vec()?;
        let mut out = vec![0i64; xi.len()];
        for o in 0..outer {
            for inn in 0..inner {
                let mut acc = 0i64;
                for step in 0..dim {
                    let a = if reverse { dim - 1 - step } else { step };
                    let idx = (o * dim + a) * inner + inn;
                    if exclusive {
                        out[idx] = acc;
                        acc += xi[idx];
                    } else {
                        acc += xi[idx];
                        out[idx] = acc;
                    }
                }
            }
        }
        return if x.dtype() == DType::I32 {
            Tensor::new(
                x.shape.clone(),
                TensorData::I32(out.into_iter().map(|v| v as i32).collect()),
            )
        } else {
            Tensor::from_i64(x.shape.clone(), out)
        };
    }

    let xf = x.to_f32_vec()?;
    let mut out = vec![0.0f32; xf.len()];
    for o in 0..outer {
        for inn in 0..inner {
            let mut acc = 0.0f32;
            for step in 0..dim {
                let a = if reverse { dim - 1 - step } else { step };
                let idx = (o * dim + a) * inner + inn;
                if exclusive {
                    out[idx] = acc;
                    acc += xf[idx];
                } else {
                    acc += xf[idx];
                    out[idx] = acc;
                }
            }
        }
    }
    wrap_f16_or_f32(x.dtype(), x.shape.clone(), out)
}

// --- Shape / Indexing / Structural ---

fn eval_shape(node: &NodeProto, x: &Tensor) -> Result<Tensor, String> {
    let ndim = x.ndim() as i64;
    let mut start = node.attr_i("start", 0);
    let mut end = node.attr_i("end", ndim);
    if start < 0 {
        start += ndim;
    }
    if end < 0 {
        end += ndim;
    }
    let s = start.clamp(0, ndim) as usize;
    let e = end.clamp(s as i64, ndim) as usize;
    let dims: Vec<i64> = x.shape[s..e].iter().map(|&d| d as i64).collect();
    Tensor::from_i64(vec![dims.len()], dims)
}

fn eval_reshape(node: &NodeProto, data: &Tensor, shape_t: &Tensor) -> Result<Tensor, String> {
    let allowzero = node.attr_i("allowzero", 0) != 0;
    let req = shape_t.to_i64_vec()?;
    let total = data.numel();
    let mut out_shape = Vec::with_capacity(req.len());
    let mut neg_idx: Option<usize> = None;
    let mut known_prod: usize = 1;

    for (i, &d) in req.iter().enumerate() {
        if d == -1 {
            if neg_idx.is_some() {
                return Err(String::from("Reshape: multiple -1 dimensions"));
            }
            neg_idx = Some(i);
            out_shape.push(1);
        } else if d == 0 && !allowzero {
            let orig = *data
                .shape
                .get(i)
                .ok_or_else(|| format!("Reshape 0 out of rank bounds for {:?}", data.shape))?;
            out_shape.push(orig);
            known_prod = known_prod
                .checked_mul(orig)
                .ok_or_else(|| String::from("Reshape overflow"))?;
        } else if d < -1 {
            return Err(format!("Reshape: invalid dim {d}"));
        } else {
            let ud = d as usize;
            out_shape.push(ud);
            known_prod = known_prod
                .checked_mul(ud)
                .ok_or_else(|| String::from("Reshape overflow"))?;
        }
    }

    if let Some(idx) = neg_idx {
        if known_prod == 0 || !total.is_multiple_of(known_prod) {
            return Err(format!(
                "Reshape: cannot infer -1 for {total} elements with product {known_prod}"
            ));
        }
        out_shape[idx] = total / known_prod;
    }
    if checked_numel(&out_shape)? != total {
        return Err(format!(
            "Reshape: element count mismatch {:?} -> {:?}",
            data.shape, out_shape
        ));
    }
    Ok(Tensor {
        shape: out_shape,
        data: data.data.clone(),
    })
}

fn eval_flatten(node: &NodeProto, data: &Tensor) -> Result<Tensor, String> {
    let axis = if data.ndim() == 0 {
        0
    } else {
        let a = node.attr_i("axis", 1);
        if a == data.ndim() as i64 {
            data.ndim()
        } else {
            normalize_axis(a, data.ndim())?
        }
    };
    let d0: usize = data.shape[..axis].iter().product();
    let d1: usize = data.shape[axis..].iter().product();
    Ok(Tensor {
        shape: vec![d0, d1],
        data: data.data.clone(),
    })
}

fn clone_reindexed<F: FnMut(&[usize]) -> usize>(
    data: &Tensor,
    out_shape: Vec<usize>,
    mut map_src_idx: F,
) -> Result<Tensor, String> {
    let out_numel = checked_numel(&out_shape)?;
    let rank = out_shape.len();
    let mut indices = Vec::with_capacity(out_numel);
    if out_numel > 0 {
        let mut coords = vec![0usize; rank];
        for _ in 0..out_numel {
            indices.push(map_src_idx(&coords));
            for d in (0..rank).rev() {
                coords[d] += 1;
                if coords[d] < out_shape[d] {
                    break;
                }
                coords[d] = 0;
            }
        }
    }
    gather_by_flat_indices(data, out_shape, &indices)
}

fn gather_by_flat_indices(
    data: &Tensor,
    out_shape: Vec<usize>,
    indices: &[usize],
) -> Result<Tensor, String> {
    let storage = match &data.data {
        TensorData::F32(v) => TensorData::F32(indices.iter().map(|&i| v[i]).collect()),
        TensorData::F16(v) => TensorData::F16(indices.iter().map(|&i| v[i]).collect()),
        TensorData::BF16(v) => TensorData::BF16(indices.iter().map(|&i| v[i]).collect()),
        TensorData::F64(v) => TensorData::F64(indices.iter().map(|&i| v[i]).collect()),
        TensorData::I64(v) => TensorData::I64(indices.iter().map(|&i| v[i]).collect()),
        TensorData::I32(v) => TensorData::I32(indices.iter().map(|&i| v[i]).collect()),
        TensorData::I8(v) => TensorData::I8(indices.iter().map(|&i| v[i]).collect()),
        TensorData::U8(v) => TensorData::U8(indices.iter().map(|&i| v[i]).collect()),
        TensorData::Bool(v) => TensorData::Bool(indices.iter().map(|&i| v[i]).collect()),
    };
    Tensor::new(out_shape, storage)
}

fn eval_transpose(node: &NodeProto, x: &Tensor) -> Result<Tensor, String> {
    let ndim = x.ndim();
    if ndim <= 1 {
        return Ok(x.clone());
    }
    let perm: Vec<usize> = match node.attr("perm") {
        Some(a) if !a.ints.is_empty() => a
            .ints
            .iter()
            .map(|&p| normalize_axis(p, ndim))
            .collect::<Result<Vec<_>, _>>()?,
        _ => (0..ndim).rev().collect(),
    };
    if perm.len() != ndim {
        return Err(format!("Transpose: perm len {} != rank {ndim}", perm.len()));
    }
    // Fast path for contiguous identity permutation.
    if perm.iter().enumerate().all(|(i, &p)| i == p) {
        return Ok(x.clone());
    }
    let in_strides = row_major_strides(&x.shape);
    let out_shape: Vec<usize> = perm.iter().map(|&p| x.shape[p]).collect();
    clone_reindexed(x, out_shape, |coords| {
        let mut src_idx = 0usize;
        for (o_axis, &i_axis) in perm.iter().enumerate() {
            src_idx += coords[o_axis] * in_strides[i_axis];
        }
        src_idx
    })
}

fn eval_squeeze(node: &NodeProto, x: &Tensor, axes_t: Option<&Tensor>) -> Result<Tensor, String> {
    let ndim = x.ndim();
    let raw_axes = match axes_t {
        Some(t) => Some(t.to_i64_vec()?),
        None => node
            .attr("axes")
            .map(|a| a.ints.clone())
            .filter(|v| !v.is_empty()),
    };
    let mut drop_axis = vec![false; ndim];
    if let Some(axes) = raw_axes {
        for ax in axes {
            let a = normalize_axis(ax, ndim)?;
            if x.shape[a] != 1 {
                return Err(format!("Squeeze: axis {a} has dim {} != 1", x.shape[a]));
            }
            drop_axis[a] = true;
        }
    } else {
        for (i, &d) in x.shape.iter().enumerate() {
            if d == 1 {
                drop_axis[i] = true;
            }
        }
    }
    let mut out_shape = Vec::new();
    for (i, &d) in x.shape.iter().enumerate() {
        if !drop_axis[i] {
            out_shape.push(d);
        }
    }
    Ok(Tensor {
        shape: out_shape,
        data: x.data.clone(),
    })
}

fn eval_unsqueeze(node: &NodeProto, x: &Tensor, axes_t: Option<&Tensor>) -> Result<Tensor, String> {
    let raw_axes = match axes_t {
        Some(t) => t.to_i64_vec()?,
        None => node
            .attr("axes")
            .map(|a| a.ints.clone())
            .ok_or_else(|| String::from("Unsqueeze missing axes"))?,
    };
    let out_rank = x.ndim() + raw_axes.len();
    let mut is_one = vec![false; out_rank];
    for ax in raw_axes {
        let a = normalize_axis(ax, out_rank)?;
        if is_one[a] {
            return Err(format!("Unsqueeze duplicate axis {a}"));
        }
        is_one[a] = true;
    }
    let mut out_shape = Vec::with_capacity(out_rank);
    let mut si = 0usize;
    for flag in is_one {
        if flag {
            out_shape.push(1);
        } else {
            out_shape.push(x.shape[si]);
            si += 1;
        }
    }
    Ok(Tensor {
        shape: out_shape,
        data: x.data.clone(),
    })
}

fn eval_gather(node: &NodeProto, data: &Tensor, indices: &Tensor) -> Result<Tensor, String> {
    let ndim = data.ndim();
    if ndim == 0 {
        return Err(String::from("Gather requires data rank >= 1"));
    }
    let axis = normalize_axis(node.attr_i("axis", 0), ndim)?;
    let axis_dim = data.shape[axis];
    let idx_i = indices.to_i64_vec()?;

    let mut out_shape = Vec::with_capacity(ndim - 1 + indices.ndim());
    out_shape.extend_from_slice(&data.shape[..axis]);
    out_shape.extend_from_slice(&indices.shape);
    out_shape.extend_from_slice(&data.shape[axis + 1..]);

    let outer: usize = data.shape[..axis].iter().product();
    let inner: usize = data.shape[axis + 1..].iter().product();
    let q_len = idx_i.len();

    let mut flat_indices = Vec::with_capacity(outer * q_len * inner);
    for o in 0..outer {
        for &raw in &idx_i {
            let resolved = if raw < 0 { raw + axis_dim as i64 } else { raw };
            if resolved < 0 || resolved >= axis_dim as i64 {
                return Err(format!(
                    "Gather index {raw} out of bounds for dim {axis_dim}"
                ));
            }
            let base = (o * axis_dim + resolved as usize) * inner;
            for j in 0..inner {
                flat_indices.push(base + j);
            }
        }
    }
    gather_by_flat_indices(data, out_shape, &flat_indices)
}

fn eval_gather_elements(
    node: &NodeProto,
    data: &Tensor,
    indices: &Tensor,
) -> Result<Tensor, String> {
    let ndim = data.ndim();
    let axis = normalize_axis(node.attr_i("axis", 0), ndim)?;
    let idx_i = indices.to_i64_vec()?;
    let in_strides = row_major_strides(&data.shape);
    let out_shape = indices.shape.clone();
    let out_numel = checked_numel(&out_shape)?;
    let mut flat = Vec::with_capacity(out_numel);
    let mut coords = vec![0usize; out_shape.len()];
    let axis_dim = data.shape[axis] as i64;

    for &raw_i in &idx_i {
        let mut idx_val = raw_i;
        if idx_val < 0 {
            idx_val += axis_dim;
        }
        if idx_val < 0 || idx_val >= axis_dim {
            return Err(format!("GatherElements index {raw_i} out of bounds"));
        }
        let mut src = 0usize;
        for d in 0..ndim {
            let c = if d == axis {
                idx_val as usize
            } else {
                coords[d]
            };
            src += c * in_strides[d];
        }
        flat.push(src);
        for d in (0..out_shape.len()).rev() {
            coords[d] += 1;
            if coords[d] < out_shape[d] {
                break;
            }
            coords[d] = 0;
        }
    }
    gather_by_flat_indices(data, out_shape, &flat)
}

fn eval_gather_nd(node: &NodeProto, data: &Tensor, indices: &Tensor) -> Result<Tensor, String> {
    let batch_dims = node.attr_i("batch_dims", 0).max(0) as usize;
    let k = *indices
        .shape
        .last()
        .ok_or_else(|| String::from("GatherND requires indices rank >= 1"))?;
    let in_strides = row_major_strides(&data.shape);
    let slice_shape = &data.shape[batch_dims + k..];
    let slice_size: usize = slice_shape.iter().product();

    let mut out_shape = Vec::new();
    out_shape.extend_from_slice(&indices.shape[..indices.ndim() - 1]);
    out_shape.extend_from_slice(slice_shape);

    let idx_vals = indices.to_i64_vec()?;
    let batch_count: usize = indices.shape[..batch_dims].iter().product();
    let per_batch_queries: usize = indices.shape[batch_dims..indices.ndim() - 1]
        .iter()
        .product();
    let data_batch_stride: usize = data.shape[batch_dims..].iter().product();

    let mut flat = Vec::with_capacity(batch_count * per_batch_queries * slice_size);
    for b in 0..batch_count {
        let data_base = b * data_batch_stride;
        for q in 0..per_batch_queries {
            let q_base = (b * per_batch_queries + q) * k;
            let mut offset = data_base;
            for j in 0..k {
                let axis = batch_dims + j;
                let dim = data.shape[axis] as i64;
                let mut ix = idx_vals[q_base + j];
                if ix < 0 {
                    ix += dim;
                }
                if ix < 0 || ix >= dim {
                    return Err(format!("GatherND index out of bounds at axis {axis}"));
                }
                offset += (ix as usize) * in_strides[axis];
            }
            for s in 0..slice_size {
                flat.push(offset + s);
            }
        }
    }
    gather_by_flat_indices(data, out_shape, &flat)
}

fn eval_slice(node: &NodeProto, inputs: &[Option<&Tensor>]) -> Result<Tensor, String> {
    let data = inputs[0].ok_or_else(|| String::from("Slice missing data"))?;
    let ndim = data.ndim();
    let starts: Vec<i64>;
    let ends: Vec<i64>;
    let axes: Vec<i64>;
    let steps: Vec<i64>;

    if inputs.len() >= 3 && inputs[1].is_some() && inputs[2].is_some() {
        starts = inputs[1].unwrap().to_i64_vec()?;
        ends = inputs[2].unwrap().to_i64_vec()?;
        axes = if let Some(Some(a)) = inputs.get(3) {
            a.to_i64_vec()?
        } else {
            (0..starts.len() as i64).collect()
        };
        steps = if let Some(Some(s)) = inputs.get(4) {
            s.to_i64_vec()?
        } else {
            vec![1; starts.len()]
        };
    } else {
        starts = node
            .attr("starts")
            .map(|a| a.ints.clone())
            .ok_or_else(|| String::from("Slice missing starts"))?;
        ends = node
            .attr("ends")
            .map(|a| a.ints.clone())
            .ok_or_else(|| String::from("Slice missing ends"))?;
        axes = node
            .attr("axes")
            .map(|a| a.ints.clone())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| (0..starts.len() as i64).collect());
        steps = vec![1; starts.len()];
    }

    let mut ax_start = vec![0isize; ndim];
    let mut ax_step = vec![1isize; ndim];
    let mut out_shape = data.shape.clone();

    for i in 0..starts.len() {
        let a = normalize_axis(axes[i], ndim)?;
        let dim = data.shape[a] as i64;
        let step = steps[i];
        if step == 0 {
            return Err(String::from("Slice step cannot be 0"));
        }
        let mut s = starts[i];
        let mut e = ends[i];
        if s < 0 {
            s += dim;
        }
        if e < 0 {
            e += dim;
        }
        if step > 0 {
            s = s.clamp(0, dim);
            e = e.clamp(0, dim);
            let len = if e > s {
                ((e - s - 1) / step + 1) as usize
            } else {
                0
            };
            ax_start[a] = s as isize;
            ax_step[a] = step as isize;
            out_shape[a] = len;
        } else {
            s = s.clamp(-1, dim - 1);
            e = e.clamp(-1, dim - 1);
            let len = if s > e {
                ((s - e - 1) / (-step) + 1) as usize
            } else {
                0
            };
            ax_start[a] = s as isize;
            ax_step[a] = step as isize;
            out_shape[a] = len;
        }
    }

    let in_strides = row_major_strides(&data.shape);
    clone_reindexed(data, out_shape, |coords| {
        let mut src = 0usize;
        for d in 0..ndim {
            let pos = ax_start[d] + (coords[d] as isize) * ax_step[d];
            src += (pos as usize) * in_strides[d];
        }
        src
    })
}

fn eval_concat(node: &NodeProto, inputs: &[Option<&Tensor>]) -> Result<Tensor, String> {
    let tensors: Vec<&Tensor> = inputs.iter().filter_map(|o| *o).collect();
    if tensors.is_empty() {
        return Err(String::from("Concat requires at least 1 input"));
    }
    let first = tensors[0];
    let ndim = first.ndim();
    let axis = normalize_axis(node.attr_i("axis", 0), ndim)?;
    let dtype = first.dtype();

    let mut out_axis_dim = 0usize;
    for t in &tensors {
        if t.ndim() != ndim {
            return Err(format!("Concat rank mismatch: {} vs {ndim}", t.ndim()));
        }
        for d in 0..ndim {
            if d != axis && t.shape[d] != first.shape[d] {
                return Err(format!(
                    "Concat shape mismatch: {:?} vs {:?}",
                    t.shape, first.shape
                ));
            }
        }
        out_axis_dim += t.shape[axis];
    }

    let mut out_shape = first.shape.clone();
    out_shape[axis] = out_axis_dim;
    let outer: usize = first.shape[..axis].iter().product();
    let inner: usize = first.shape[axis + 1..].iter().product();
    let cast_buf: Vec<Tensor> = tensors
        .iter()
        .map(|t| t.cast(dtype))
        .collect::<Result<Vec<_>, _>>()?;

    macro_rules! concat_variant {
        ($variant:ident, $ty:ty) => {{
            let mut out: Vec<$ty> = Vec::with_capacity(checked_numel(&out_shape)?);
            for o in 0..outer {
                for t in &cast_buf {
                    let slice = match &t.data {
                        TensorData::$variant(v) => v,
                        _ => unreachable!(),
                    };
                    let chunk = t.shape[axis] * inner;
                    out.extend_from_slice(&slice[o * chunk..(o + 1) * chunk]);
                }
            }
            Tensor::new(out_shape, TensorData::$variant(out))
        }};
    }

    match dtype {
        DType::F32 => concat_variant!(F32, f32),
        DType::F16 => concat_variant!(F16, u16),
        DType::BF16 => concat_variant!(BF16, u16),
        DType::F64 => concat_variant!(F64, f64),
        DType::I64 => concat_variant!(I64, i64),
        DType::I32 => concat_variant!(I32, i32),
        DType::I8 => concat_variant!(I8, i8),
        DType::U8 => concat_variant!(U8, u8),
        DType::Bool => concat_variant!(Bool, bool),
    }
}

fn eval_split(
    node: &NodeProto,
    x: &Tensor,
    split_t: Option<&Tensor>,
) -> Result<Vec<Tensor>, String> {
    let ndim = x.ndim();
    let axis = normalize_axis(node.attr_i("axis", 0), ndim)?;
    let axis_dim = x.shape[axis];

    let sizes: Vec<usize> = if let Some(t) = split_t {
        t.to_i64_vec()?
            .into_iter()
            .map(|v| v.max(0) as usize)
            .collect()
    } else if let Some(a) = node.attr("split")
        && !a.ints.is_empty()
    {
        a.ints.iter().map(|&v| v.max(0) as usize).collect()
    } else {
        let num_out = node
            .attr("num_outputs")
            .and_then(|a| a.i)
            .map(|v| v.max(1) as usize)
            .unwrap_or_else(|| node.outputs.len().max(1));
        let base = axis_dim / num_out;
        let rem = axis_dim % num_out;
        (0..num_out).map(|i| base + usize::from(i < rem)).collect()
    };

    let outer: usize = x.shape[..axis].iter().product();
    let inner: usize = x.shape[axis + 1..].iter().product();
    let in_strides = row_major_strides(&x.shape);
    let mut results = Vec::with_capacity(sizes.len());
    let mut offset = 0usize;

    for sz in sizes {
        let mut s_shape = x.shape.clone();
        s_shape[axis] = sz;
        let mut flat = Vec::with_capacity(outer * sz * inner);
        for o in 0..outer {
            let base = o * axis_dim * inner + offset * inner;
            for j in 0..sz * inner {
                flat.push(base + j);
            }
        }
        let _ = &in_strides;
        results.push(gather_by_flat_indices(x, s_shape, &flat)?);
        offset += sz;
    }
    Ok(results)
}

fn eval_expand(x: &Tensor, shape_t: &Tensor) -> Result<Tensor, String> {
    let target: Vec<usize> = shape_t
        .to_i64_vec()?
        .into_iter()
        .map(|d| d.max(0) as usize)
        .collect();
    let out_shape = broadcast_shape(&x.shape, &target)?;
    let strides = broadcast_strides(&x.shape, &out_shape);
    clone_reindexed(x, out_shape, |coords| {
        coords
            .iter()
            .zip(strides.iter())
            .map(|(&c, &s)| c * s)
            .sum()
    })
}

fn eval_tile(x: &Tensor, reps_t: &Tensor) -> Result<Tensor, String> {
    let reps: Vec<usize> = reps_t
        .to_i64_vec()?
        .into_iter()
        .map(|d| d.max(0) as usize)
        .collect();
    let ndim = x.ndim();
    if reps.len() != ndim {
        return Err(format!("Tile: reps len {} != rank {ndim}", reps.len()));
    }
    let out_shape: Vec<usize> = x
        .shape
        .iter()
        .zip(reps.iter())
        .map(|(&d, &r)| d * r)
        .collect();
    let in_strides = row_major_strides(&x.shape);
    clone_reindexed(x, out_shape, |coords| {
        let mut idx = 0usize;
        for d in 0..ndim {
            idx += (coords[d] % x.shape[d]) * in_strides[d];
        }
        idx
    })
}

fn eval_pad(
    node: &NodeProto,
    x: &Tensor,
    pads_t: &Tensor,
    const_t: Option<&Tensor>,
    axes_t: Option<&Tensor>,
) -> Result<Tensor, String> {
    let ndim = x.ndim();
    let mode = node.attr_s("mode", "constant");
    if mode != "constant" {
        return Err(format!("Pad: unsupported mode '{mode}'"));
    }
    let pads_raw = pads_t.to_i64_vec()?;
    let half = pads_raw.len() / 2;
    let axes: Vec<usize> = if let Some(at) = axes_t {
        at.to_i64_vec()?
            .into_iter()
            .map(|a| normalize_axis(a, ndim))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        (0..ndim).collect()
    };
    let mut pb = vec![0isize; ndim];
    let mut pa = vec![0isize; ndim];
    for (i, &ax) in axes.iter().enumerate() {
        pb[ax] = pads_raw[i] as isize;
        pa[ax] = pads_raw[i + half] as isize;
    }
    let mut out_shape = Vec::with_capacity(ndim);
    for d in 0..ndim {
        let dim = (x.shape[d] as isize) + pb[d] + pa[d];
        if dim < 0 {
            return Err(format!("Pad: negative output dim at axis {d}"));
        }
        out_shape.push(dim as usize);
    }

    let fill_f32 = match const_t {
        Some(t) => t.to_f32_vec()?[0],
        None => 0.0,
    };
    let xf = x.to_f32_vec()?;
    let out_numel = checked_numel(&out_shape)?;
    let in_strides = row_major_strides(&x.shape);
    let mut out = vec![fill_f32; out_numel];
    let mut coords = vec![0usize; ndim];
    for dst in &mut out {
        let mut inside = true;
        let mut src_idx = 0usize;
        for d in 0..ndim {
            let ic = (coords[d] as isize) - pb[d];
            if ic < 0 || ic >= x.shape[d] as isize {
                inside = false;
                break;
            }
            src_idx += (ic as usize) * in_strides[d];
        }
        if inside {
            *dst = xf[src_idx];
        }
        for d in (0..ndim).rev() {
            coords[d] += 1;
            if coords[d] < out_shape[d] {
                break;
            }
            coords[d] = 0;
        }
    }
    Tensor::from_f32(out_shape, out)?.cast(x.dtype())
}

fn eval_range(start: &Tensor, limit: &Tensor, delta: &Tensor) -> Result<Tensor, String> {
    if matches!(start.dtype(), DType::I64 | DType::I32) {
        let s = start.to_i64_vec()?[0];
        let l = limit.to_i64_vec()?[0];
        let d = delta.to_i64_vec()?[0];
        if d == 0 {
            return Err(String::from("Range delta cannot be 0"));
        }
        let mut vals = Vec::new();
        let mut cur = s;
        while (d > 0 && cur < l) || (d < 0 && cur > l) {
            vals.push(cur);
            cur += d;
        }
        let shape = vec![vals.len()];
        if start.dtype() == DType::I32 {
            Tensor::new(
                shape,
                TensorData::I32(vals.into_iter().map(|v| v as i32).collect()),
            )
        } else {
            Tensor::from_i64(shape, vals)
        }
    } else {
        let s = start.to_f32_vec()?[0];
        let l = limit.to_f32_vec()?[0];
        let d = delta.to_f32_vec()?[0];
        if d == 0.0 {
            return Err(String::from("Range delta cannot be 0.0"));
        }
        let mut vals = Vec::new();
        let mut cur = s;
        while (d > 0.0 && cur < l) || (d < 0.0 && cur > l) {
            vals.push(cur);
            cur += d;
        }
        wrap_f16_or_f32(start.dtype(), vec![vals.len()], vals)
    }
}

fn eval_where(cond: &Tensor, x: &Tensor, y: &Tensor) -> Result<Tensor, String> {
    let target = promote_numeric(x.dtype(), y.dtype());
    let out_shape = broadcast_shape(&cond.shape, &broadcast_shape(&x.shape, &y.shape)?)?;
    let numel = checked_numel(&out_shape)?;
    let cb = cond.to_bool_vec();
    let sc = broadcast_strides(&cond.shape, &out_shape);
    let sx = broadcast_strides(&x.shape, &out_shape);
    let sy = broadcast_strides(&y.shape, &out_shape);

    let rank = out_shape.len();
    let mut coords = vec![0usize; rank];
    let (mut ic, mut ix, mut iy) = (0usize, 0usize, 0usize);

    if matches!(x.dtype(), DType::Bool) && matches!(y.dtype(), DType::Bool) {
        let (xb, yb) = (x.to_bool_vec(), y.to_bool_vec());
        let mut out = Vec::with_capacity(numel);
        for _ in 0..numel {
            out.push(if cb[ic] { xb[ix] } else { yb[iy] });
            for d in (0..rank).rev() {
                coords[d] += 1;
                if coords[d] < out_shape[d] {
                    ic += sc[d];
                    ix += sx[d];
                    iy += sy[d];
                    break;
                }
                ic -= (coords[d] - 1) * sc[d];
                ix -= (coords[d] - 1) * sx[d];
                iy -= (coords[d] - 1) * sy[d];
                coords[d] = 0;
            }
        }
        return Tensor::new(out_shape, TensorData::Bool(out));
    }

    if matches!(target, DType::I64 | DType::I32) {
        let (xi, yi) = (x.to_i64_vec()?, y.to_i64_vec()?);
        let mut out = Vec::with_capacity(numel);
        for _ in 0..numel {
            out.push(if cb[ic] { xi[ix] } else { yi[iy] });
            for d in (0..rank).rev() {
                coords[d] += 1;
                if coords[d] < out_shape[d] {
                    ic += sc[d];
                    ix += sx[d];
                    iy += sy[d];
                    break;
                }
                ic -= (coords[d] - 1) * sc[d];
                ix -= (coords[d] - 1) * sx[d];
                iy -= (coords[d] - 1) * sy[d];
                coords[d] = 0;
            }
        }
        return if target == DType::I32 {
            Tensor::new(
                out_shape,
                TensorData::I32(out.into_iter().map(|v| v as i32).collect()),
            )
        } else {
            Tensor::from_i64(out_shape, out)
        };
    }

    let (xf, yf) = (x.to_f32_vec()?, y.to_f32_vec()?);
    let mut out = Vec::with_capacity(numel);
    for _ in 0..numel {
        out.push(if cb[ic] { xf[ix] } else { yf[iy] });
        for d in (0..rank).rev() {
            coords[d] += 1;
            if coords[d] < out_shape[d] {
                ic += sc[d];
                ix += sx[d];
                iy += sy[d];
                break;
            }
            ic -= (coords[d] - 1) * sc[d];
            ix -= (coords[d] - 1) * sx[d];
            iy -= (coords[d] - 1) * sy[d];
            coords[d] = 0;
        }
    }
    wrap_f16_or_f32(target, out_shape, out)
}

fn eval_trilu(node: &NodeProto, x: &Tensor, k_t: Option<&Tensor>) -> Result<Tensor, String> {
    if x.ndim() < 2 {
        return Err(String::from("Trilu requires rank >= 2"));
    }
    let upper = node.attr_i("upper", 1) != 0;
    let k = match k_t {
        Some(t) => t.to_i64_vec()?[0] as isize,
        None => 0,
    };
    let rows = x.shape[x.ndim() - 2];
    let cols = x.shape[x.ndim() - 1];
    let mats: usize = x.shape[..x.ndim() - 2].iter().product();
    let xf = x.to_f32_vec()?;
    let mut out = xf;
    for m in 0..mats {
        let base = m * rows * cols;
        for r in 0..rows {
            for c in 0..cols {
                let keep = if upper {
                    (c as isize) - (r as isize) >= k
                } else {
                    (c as isize) - (r as isize) <= k
                };
                if !keep {
                    out[base + r * cols + c] = 0.0;
                }
            }
        }
    }
    wrap_f16_or_f32(x.dtype(), x.shape.clone(), out)
}

fn eval_nonzero(x: &Tensor) -> Result<Tensor, String> {
    let ndim = x.ndim();
    let flags = x.to_bool_vec();
    let mut coords = vec![0usize; ndim];
    let mut nz_coords = Vec::new();
    let mut count = 0usize;
    for &b in &flags {
        if b {
            nz_coords.extend(coords.iter().map(|&c| c as i64));
            count += 1;
        }
        for d in (0..ndim).rev() {
            coords[d] += 1;
            if coords[d] < x.shape[d] {
                break;
            }
            coords[d] = 0;
        }
    }
    // Result shape is [ndim, count], transpose stored [count, ndim].
    let mut transposed = Vec::with_capacity(ndim * count);
    for ax in 0..ndim {
        for c in 0..count {
            transposed.push(nz_coords[c * ndim + ax]);
        }
    }
    Tensor::from_i64(vec![ndim, count], transposed)
}

fn eval_scatter_nd(data: &Tensor, indices: &Tensor, updates: &Tensor) -> Result<Tensor, String> {
    let k = *indices
        .shape
        .last()
        .ok_or_else(|| String::from("ScatterND indices rank >= 1"))?;
    let strides = row_major_strides(&data.shape);
    let slice_size: usize = data.shape[k..].iter().product();
    let num_updates = indices.numel() / k;
    let idx_vals = indices.to_i64_vec()?;

    let mut out = data.to_f32_vec()?;
    let up = updates.to_f32_vec()?;
    for u in 0..num_updates {
        let mut off = 0usize;
        for j in 0..k {
            let dim = data.shape[j] as i64;
            let mut ix = idx_vals[u * k + j];
            if ix < 0 {
                ix += dim;
            }
            off += (ix as usize) * strides[j];
        }
        out[off..off + slice_size].copy_from_slice(&up[u * slice_size..(u + 1) * slice_size]);
    }
    wrap_f16_or_f32(data.dtype(), data.shape.clone(), out)
}

fn eval_one_hot(
    node: &NodeProto,
    indices: &Tensor,
    depth_t: &Tensor,
    values: &Tensor,
) -> Result<Tensor, String> {
    let depth = depth_t.to_i64_vec()?[0].max(0) as usize;
    let vals = values.to_f32_vec()?;
    let (off_v, on_v) = (vals[0], vals[1]);
    let raw_axis = node.attr_i("axis", -1);
    let out_rank = indices.ndim() + 1;
    let axis = normalize_axis(raw_axis, out_rank)?;
    let idx = indices.to_i64_vec()?;

    let mut out_shape = indices.shape.clone();
    out_shape.insert(axis, depth);
    let outer: usize = indices.shape[..axis].iter().product();
    let inner: usize = indices.shape[axis..].iter().product();
    let mut out = vec![off_v; outer * depth * inner];

    for o in 0..outer {
        for inn in 0..inner {
            let mut v = idx[o * inner + inn];
            if v < 0 {
                v += depth as i64;
            }
            if v >= 0 && (v as usize) < depth {
                out[(o * depth + (v as usize)) * inner + inn] = on_v;
            }
        }
    }
    Tensor::from_f32(out_shape, out)?.cast(values.dtype())
}
