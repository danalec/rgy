// SPDX-License-Identifier: AGPL-3.0-only

//! Clean-room `#![no_std]` ONNX Protobuf v3 (`onnx.proto3`) decoder.
//!
//! Decodes `ModelProto`, `GraphProto`, `NodeProto`, `AttributeProto`,
//! `TensorProto`, and `ValueInfoProto` directly from wire bytes without any
//! external protobuf crate. Supports packed and unpacked repeated scalars,
//! IEEE float16/bfloat16, quantized `int8`/`uint8` payloads, and `external_data`
//! weight files under `#[cfg(feature = "std")]`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::tensor::{DType, Tensor, TensorData};

/// A decoded ONNX model (`ModelProto`).
#[derive(Debug, Clone)]
pub struct ModelProto {
    pub ir_version: i64,
    pub opset_version: i64,
    pub graph: GraphProto,
}

/// An ONNX computation graph (`GraphProto`).
#[derive(Debug, Clone, Default)]
pub struct GraphProto {
    pub name: String,
    pub nodes: Vec<NodeProto>,
    pub initializers: Vec<(String, Tensor)>,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

/// An ONNX operator node (`NodeProto`).
#[derive(Debug, Clone, Default)]
pub struct NodeProto {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub name: String,
    pub op_type: String,
    pub domain: String,
    pub attrs: Vec<AttributeProto>,
}

impl NodeProto {
    /// Look up an attribute by exact name.
    pub fn attr(&self, name: &str) -> Option<&AttributeProto> {
        self.attrs.iter().find(|a| a.name == name)
    }

    /// Read a scalar integer attribute, falling back to `default`.
    pub fn attr_i(&self, name: &str, default: i64) -> i64 {
        self.attr(name).and_then(|a| a.i).unwrap_or(default)
    }

    /// Read a scalar float attribute, falling back to `default`.
    pub fn attr_f(&self, name: &str, default: f32) -> f32 {
        self.attr(name).and_then(|a| a.f).unwrap_or(default)
    }

    /// Read a UTF-8 string attribute, falling back to `default`.
    pub fn attr_s<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        self.attr(name)
            .and_then(|a| a.s.as_deref())
            .and_then(|b| core::str::from_utf8(b).ok())
            .unwrap_or(default)
    }
}

/// An ONNX node attribute (`AttributeProto`).
#[derive(Debug, Clone, Default)]
pub struct AttributeProto {
    pub name: String,
    pub f: Option<f32>,
    pub i: Option<i64>,
    pub s: Option<Vec<u8>>,
    pub t: Option<Tensor>,
    pub floats: Vec<f32>,
    pub ints: Vec<i64>,
    pub strings: Vec<Vec<u8>>,
    pub tensors: Vec<Tensor>,
}

/// Parse an in-memory ONNX `ModelProto` (`#![no_std]`-compatible; rejects
/// external tensor weights because there is no filesystem base directory).
pub fn parse_model_bytes(data: &[u8]) -> Result<ModelProto, String> {
    parse_model_impl(data, None)
}

/// Parse an ONNX file from disk, resolving relative `external_data` tensors
/// against the `.onnx` file's parent directory.
#[cfg(feature = "std")]
pub fn parse_model_path(path: &std::path::Path) -> Result<ModelProto, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read ONNX model: {e}"))?;
    let base_dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    parse_model_impl(&bytes, Some(base_dir))
}

#[cfg(feature = "std")]
type BaseDir<'a> = Option<&'a std::path::Path>;
#[cfg(not(feature = "std"))]
type BaseDir<'a> = Option<&'a ()>;

fn parse_model_impl(data: &[u8], base_dir: BaseDir<'_>) -> Result<ModelProto, String> {
    if data.is_empty() {
        return Err(String::from("empty ONNX payload"));
    }
    let mut ir_version = 0i64;
    let mut opset_version = 0i64;
    let mut graph: Option<GraphProto> = None;
    let mut saw_field = false;

    let mut p = 0usize;
    while p < data.len() {
        let (field, wire) =
            read_tag(data, &mut p).ok_or_else(|| String::from("invalid ONNX protobuf tag"))?;
        saw_field = true;
        match (field, wire) {
            (1, 0) => ir_version = read_signed_varint(data, &mut p)?,
            (2 | 3 | 4 | 6, 2) => {
                let _ = read_len_bytes_res(data, &mut p)?;
            }
            (5, 0) => {
                let _ = read_varint_res(data, &mut p)?;
            }
            (7, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                graph = Some(parse_graph(sub, base_dir)?);
            }
            (8, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                let (domain, ver) = parse_opset_id(sub)?;
                if domain.is_empty() || domain == "ai.onnx" || opset_version == 0 {
                    opset_version = ver;
                }
            }
            _ => skip_field_res(data, &mut p, wire)?,
        }
    }

    if !saw_field {
        return Err(String::from("not a valid ONNX ModelProto"));
    }
    let graph = graph.ok_or_else(|| String::from("ONNX ModelProto has no graph"))?;
    if ir_version <= 0 && opset_version <= 0 && graph.nodes.is_empty() && graph.outputs.is_empty() {
        return Err(String::from(
            "ONNX ModelProto contains no valid header or graph",
        ));
    }
    if opset_version == 0 {
        opset_version = 13;
    }
    Ok(ModelProto {
        ir_version,
        opset_version,
        graph,
    })
}

fn parse_opset_id(data: &[u8]) -> Result<(String, i64), String> {
    let mut domain = String::new();
    let mut version = 0i64;
    let mut p = 0usize;
    while p < data.len() {
        let (field, wire) =
            read_tag(data, &mut p).ok_or_else(|| String::from("invalid OperatorSetIdProto"))?;
        match (field, wire) {
            (1, 2) => domain = read_string_res(data, &mut p)?,
            (2, 0) => version = read_signed_varint(data, &mut p)?,
            _ => skip_field_res(data, &mut p, wire)?,
        }
    }
    Ok((domain, version))
}

fn parse_graph(data: &[u8], base_dir: BaseDir<'_>) -> Result<GraphProto, String> {
    let mut g = GraphProto::default();
    let mut p = 0usize;
    while p < data.len() {
        let (field, wire) =
            read_tag(data, &mut p).ok_or_else(|| String::from("invalid GraphProto tag"))?;
        match (field, wire) {
            (1, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                g.nodes.push(parse_node(sub, base_dir)?);
            }
            (2, 2) => g.name = read_string_res(data, &mut p)?,
            (5, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                let (name, tensor) = parse_tensor(sub, base_dir)?;
                g.initializers.push((name, tensor));
            }
            (11, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                g.inputs.push(parse_value_info_name(sub)?);
            }
            (12, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                g.outputs.push(parse_value_info_name(sub)?);
            }
            _ => skip_field_res(data, &mut p, wire)?,
        }
    }
    Ok(g)
}

fn parse_value_info_name(data: &[u8]) -> Result<String, String> {
    let mut name = String::new();
    let mut p = 0usize;
    while p < data.len() {
        let (field, wire) =
            read_tag(data, &mut p).ok_or_else(|| String::from("invalid ValueInfoProto tag"))?;
        match (field, wire) {
            (1, 2) => name = read_string_res(data, &mut p)?,
            _ => skip_field_res(data, &mut p, wire)?,
        }
    }
    Ok(name)
}

fn parse_node(data: &[u8], base_dir: BaseDir<'_>) -> Result<NodeProto, String> {
    let mut node = NodeProto::default();
    let mut p = 0usize;
    while p < data.len() {
        let (field, wire) =
            read_tag(data, &mut p).ok_or_else(|| String::from("invalid NodeProto tag"))?;
        match (field, wire) {
            (1, 2) => node.inputs.push(read_string_res(data, &mut p)?),
            (2, 2) => node.outputs.push(read_string_res(data, &mut p)?),
            (3, 2) => node.name = read_string_res(data, &mut p)?,
            (4, 2) => node.op_type = read_string_res(data, &mut p)?,
            (5, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                node.attrs.push(parse_attr(sub, base_dir)?);
            }
            (7, 2) => node.domain = read_string_res(data, &mut p)?,
            _ => skip_field_res(data, &mut p, wire)?,
        }
    }
    Ok(node)
}

fn parse_attr(data: &[u8], base_dir: BaseDir<'_>) -> Result<AttributeProto, String> {
    let mut a = AttributeProto::default();
    let mut p = 0usize;
    while p < data.len() {
        let (field, wire) =
            read_tag(data, &mut p).ok_or_else(|| String::from("invalid AttributeProto tag"))?;
        match (field, wire) {
            (1, 2) => a.name = read_string_res(data, &mut p)?,
            (2, 5) => a.f = Some(read_f32_le(data, &mut p)?),
            (3, 0) => a.i = Some(read_signed_varint(data, &mut p)?),
            (4, 2) => a.s = Some(read_len_bytes_res(data, &mut p)?.to_vec()),
            (5, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                let (_, t) = parse_tensor(sub, base_dir)?;
                a.t = Some(t);
            }
            (7, 5) => a.floats.push(read_f32_le(data, &mut p)?),
            (7, 2) => {
                let packed = read_len_bytes_res(data, &mut p)?;
                read_packed_f32(packed, &mut a.floats)?;
            }
            (8, 0) => a.ints.push(read_signed_varint(data, &mut p)?),
            (8, 2) => {
                let packed = read_len_bytes_res(data, &mut p)?;
                read_packed_i64(packed, &mut a.ints)?;
            }
            (9, 2) => a.strings.push(read_len_bytes_res(data, &mut p)?.to_vec()),
            (10, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                let (_, t) = parse_tensor(sub, base_dir)?;
                a.tensors.push(t);
            }
            _ => skip_field_res(data, &mut p, wire)?,
        }
    }
    Ok(a)
}

fn parse_string_entry(data: &[u8]) -> Result<(String, String), String> {
    let mut key = String::new();
    let mut val = String::new();
    let mut p = 0usize;
    while p < data.len() {
        let (field, wire) =
            read_tag(data, &mut p).ok_or_else(|| String::from("invalid StringStringEntryProto"))?;
        match (field, wire) {
            (1, 2) => key = read_string_res(data, &mut p)?,
            (2, 2) => val = read_string_res(data, &mut p)?,
            _ => skip_field_res(data, &mut p, wire)?,
        }
    }
    Ok((key, val))
}

fn parse_tensor(data: &[u8], base_dir: BaseDir<'_>) -> Result<(String, Tensor), String> {
    let mut dims: Vec<i64> = Vec::new();
    let mut data_type: i32 = 0;
    let mut name = String::new();
    let mut float_data: Vec<f32> = Vec::new();
    let mut int32_data: Vec<i32> = Vec::new();
    let mut int64_data: Vec<i64> = Vec::new();
    let mut double_data: Vec<f64> = Vec::new();
    let mut uint64_data: Vec<u64> = Vec::new();
    let mut raw_data: Option<&[u8]> = None;
    let mut external_data: Vec<(String, String)> = Vec::new();
    let mut data_location: i32 = 0;

    let mut p = 0usize;
    while p < data.len() {
        let (field, wire) =
            read_tag(data, &mut p).ok_or_else(|| String::from("invalid TensorProto tag"))?;
        match (field, wire) {
            (1, 0) => dims.push(read_signed_varint(data, &mut p)?),
            (1, 2) => {
                let packed = read_len_bytes_res(data, &mut p)?;
                read_packed_i64(packed, &mut dims)?;
            }
            (2, 0) => data_type = read_signed_varint(data, &mut p)? as i32,
            (4, 5) => float_data.push(read_f32_le(data, &mut p)?),
            (4, 2) => {
                let packed = read_len_bytes_res(data, &mut p)?;
                read_packed_f32(packed, &mut float_data)?;
            }
            (5, 0) => int32_data.push(read_signed_varint(data, &mut p)? as i32),
            (5, 2) => {
                let packed = read_len_bytes_res(data, &mut p)?;
                read_packed_i32(packed, &mut int32_data)?;
            }
            (7, 0) => int64_data.push(read_signed_varint(data, &mut p)?),
            (7, 2) => {
                let packed = read_len_bytes_res(data, &mut p)?;
                read_packed_i64(packed, &mut int64_data)?;
            }
            (8, 2) => name = read_string_res(data, &mut p)?,
            (9, 2) => raw_data = Some(read_len_bytes_res(data, &mut p)?),
            (10, 1) => double_data.push(read_f64_le(data, &mut p)?),
            (10, 2) => {
                let packed = read_len_bytes_res(data, &mut p)?;
                read_packed_f64(packed, &mut double_data)?;
            }
            (11, 0) => uint64_data.push(read_varint_res(data, &mut p)?),
            (11, 2) => {
                let packed = read_len_bytes_res(data, &mut p)?;
                read_packed_u64(packed, &mut uint64_data)?;
            }
            (13, 2) => {
                let sub = read_len_bytes_res(data, &mut p)?;
                external_data.push(parse_string_entry(sub)?);
            }
            (14, 0) => data_location = read_signed_varint(data, &mut p)? as i32,
            (3, _) => return Err(format!("segmented TensorProto '{name}' is not supported")),
            _ => skip_field_res(data, &mut p, wire)?,
        }
    }

    let mut shape = Vec::with_capacity(dims.len());
    let mut numel: usize = 1;
    for &d in &dims {
        if d < 0 {
            return Err(format!("negative dimension {d} in TensorProto '{name}'"));
        }
        let ud = usize::try_from(d).map_err(|_| String::from("tensor dimension overflow"))?;
        numel = numel
            .checked_mul(ud)
            .ok_or_else(|| format!("tensor element count overflow in '{name}'"))?;
        shape.push(ud);
    }

    let dtype = DType::from_onnx(data_type)
        .ok_or_else(|| format!("unsupported TensorProto data_type {data_type} for '{name}'"))?;

    let ext_owned: Option<Vec<u8>> = if data_location == 1 {
        Some(load_external_tensor(&name, &external_data, base_dir)?)
    } else {
        None
    };
    let raw_slice = ext_owned.as_deref().or(raw_data);

    let tensor_data = if let Some(raw) = raw_slice {
        decode_raw_tensor(&name, dtype, numel, raw)?
    } else {
        decode_typed_fields(
            &name,
            dtype,
            numel,
            float_data,
            int32_data,
            int64_data,
            double_data,
            uint64_data,
        )?
    };

    Ok((
        name,
        Tensor {
            shape,
            data: tensor_data,
        },
    ))
}

#[cfg(feature = "std")]
fn load_external_tensor(
    tensor_name: &str,
    entries: &[(String, String)],
    base_dir: BaseDir<'_>,
) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};

    let base = base_dir
        .ok_or_else(|| format!("external_data tensor '{tensor_name}' requires filesystem path"))?;
    let mut location: Option<&str> = None;
    let mut offset: u64 = 0;
    let mut length: Option<usize> = None;

    for (k, v) in entries {
        match k.as_str() {
            "location" => location = Some(v.as_str()),
            "offset" => {
                offset = v
                    .parse::<u64>()
                    .map_err(|_| format!("invalid external_data offset '{v}'"))?;
            }
            "length" => {
                length = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid external_data length '{v}'"))?,
                );
            }
            _ => {}
        }
    }
    let rel =
        location.ok_or_else(|| format!("external_data tensor '{tensor_name}' missing location"))?;
    let rel_path = std::path::Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("unsafe external_data location '{rel}'"));
    }
    let full = base.join(rel_path);
    let mut file = std::fs::File::open(&full)
        .map_err(|e| format!("cannot open external_data '{}': {e}", full.display()))?;
    let meta_len = file
        .metadata()
        .map_err(|e| format!("cannot stat external_data '{}': {e}", full.display()))?
        .len();
    let to_read = match length {
        Some(len) => len,
        None => usize::try_from(meta_len.saturating_sub(offset))
            .map_err(|_| String::from("external_data length overflow"))?,
    };
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("cannot seek external_data: {e}"))?;
    let mut buf = alloc::vec![0u8; to_read];
    file.read_exact(&mut buf)
        .map_err(|e| format!("cannot read external_data: {e}"))?;
    Ok(buf)
}

#[cfg(not(feature = "std"))]
fn load_external_tensor(
    tensor_name: &str,
    _entries: &[(String, String)],
    _base_dir: BaseDir<'_>,
) -> Result<Vec<u8>, String> {
    Err(format!(
        "external_data tensor '{tensor_name}' requires std feature"
    ))
}

fn decode_raw_tensor(
    name: &str,
    dtype: DType,
    numel: usize,
    raw: &[u8],
) -> Result<TensorData, String> {
    let elem_size = dtype.byte_size();
    let need = numel
        .checked_mul(elem_size)
        .ok_or_else(|| format!("raw_data byte size overflow for '{name}'"))?;
    if raw.len() < need {
        return Err(format!(
            "TensorProto '{name}' raw_data truncated: got {} bytes, need {need}",
            raw.len()
        ));
    }
    let bytes = &raw[..need];
    Ok(match dtype {
        DType::F32 => {
            let mut out = Vec::with_capacity(numel);
            for chunk in bytes.as_chunks::<4>().0 {
                out.push(f32::from_le_bytes(*chunk));
            }
            TensorData::F32(out)
        }
        DType::F16 => {
            let mut out = Vec::with_capacity(numel);
            for chunk in bytes.as_chunks::<2>().0 {
                out.push(u16::from_le_bytes(*chunk));
            }
            TensorData::F16(out)
        }
        DType::BF16 => {
            let mut out = Vec::with_capacity(numel);
            for chunk in bytes.as_chunks::<2>().0 {
                out.push(u16::from_le_bytes(*chunk));
            }
            TensorData::BF16(out)
        }
        DType::F64 => {
            let mut out = Vec::with_capacity(numel);
            for chunk in bytes.as_chunks::<8>().0 {
                out.push(f64::from_le_bytes(*chunk));
            }
            TensorData::F64(out)
        }
        DType::I64 => {
            let mut out = Vec::with_capacity(numel);
            for chunk in bytes.as_chunks::<8>().0 {
                out.push(i64::from_le_bytes(*chunk));
            }
            TensorData::I64(out)
        }
        DType::I32 => {
            let mut out = Vec::with_capacity(numel);
            for chunk in bytes.as_chunks::<4>().0 {
                out.push(i32::from_le_bytes(*chunk));
            }
            TensorData::I32(out)
        }
        DType::I8 => TensorData::I8(bytes.iter().map(|&b| b as i8).collect()),
        DType::U8 => TensorData::U8(bytes.to_vec()),
        DType::Bool => TensorData::Bool(bytes.iter().map(|&b| b != 0).collect()),
    })
}

#[allow(clippy::too_many_arguments)]
fn decode_typed_fields(
    name: &str,
    dtype: DType,
    numel: usize,
    float_data: Vec<f32>,
    int32_data: Vec<i32>,
    int64_data: Vec<i64>,
    double_data: Vec<f64>,
    uint64_data: Vec<u64>,
) -> Result<TensorData, String> {
    if numel == 0 {
        return Ok(TensorData::empty(dtype));
    }
    match dtype {
        DType::F32 => {
            if float_data.len() != numel {
                return Err(format!(
                    "float_data len {} != {numel} for '{name}'",
                    float_data.len()
                ));
            }
            Ok(TensorData::F32(float_data))
        }
        DType::F16 => {
            if int32_data.len() != numel {
                return Err(format!(
                    "float16 int32_data len {} != {numel} for '{name}'",
                    int32_data.len()
                ));
            }
            Ok(TensorData::F16(
                int32_data.into_iter().map(|v| v as u16).collect(),
            ))
        }
        DType::BF16 => {
            if int32_data.len() != numel {
                return Err(format!(
                    "bfloat16 int32_data len {} != {numel} for '{name}'",
                    int32_data.len()
                ));
            }
            Ok(TensorData::BF16(
                int32_data.into_iter().map(|v| v as u16).collect(),
            ))
        }
        DType::F64 => {
            if double_data.len() != numel {
                return Err(format!(
                    "double_data len {} != {numel} for '{name}'",
                    double_data.len()
                ));
            }
            Ok(TensorData::F64(double_data))
        }
        DType::I64 => {
            if int64_data.len() == numel {
                Ok(TensorData::I64(int64_data))
            } else if uint64_data.len() == numel {
                Ok(TensorData::I64(
                    uint64_data.into_iter().map(|v| v as i64).collect(),
                ))
            } else {
                Err(format!(
                    "int64_data len {} != {numel} for '{name}'",
                    int64_data.len()
                ))
            }
        }
        DType::I32 => {
            if int32_data.len() != numel {
                return Err(format!(
                    "int32_data len {} != {numel} for '{name}'",
                    int32_data.len()
                ));
            }
            Ok(TensorData::I32(int32_data))
        }
        DType::I8 => {
            if int32_data.len() != numel {
                return Err(format!(
                    "int8 int32_data len {} != {numel} for '{name}'",
                    int32_data.len()
                ));
            }
            Ok(TensorData::I8(
                int32_data.into_iter().map(|v| v as i8).collect(),
            ))
        }
        DType::U8 => {
            if int32_data.len() != numel {
                return Err(format!(
                    "uint8 int32_data len {} != {numel} for '{name}'",
                    int32_data.len()
                ));
            }
            Ok(TensorData::U8(
                int32_data.into_iter().map(|v| v as u8).collect(),
            ))
        }
        DType::Bool => {
            if int32_data.len() != numel {
                return Err(format!(
                    "bool int32_data len {} != {numel} for '{name}'",
                    int32_data.len()
                ));
            }
            Ok(TensorData::Bool(
                int32_data.into_iter().map(|v| v != 0).collect(),
            ))
        }
    }
}

// --- Protobuf wire primitives (standalone `#![no_std]`) ---

#[inline]
fn read_varint(data: &[u8], p: &mut usize) -> Option<u64> {
    let b0 = *data.get(*p)?;
    if b0 < 0x80 {
        *p += 1;
        return Some(b0 as u64);
    }
    let mut val = (b0 & 0x7f) as u64;
    let mut pos = *p + 1;
    let mut shift = 7u32;
    while pos < data.len() && shift < 64 {
        let b = data[pos];
        pos += 1;
        val |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            *p = pos;
            return Some(val);
        }
        shift += 7;
    }
    None
}

#[inline]
fn read_varint_res(data: &[u8], p: &mut usize) -> Result<u64, String> {
    read_varint(data, p).ok_or_else(|| String::from("truncated protobuf varint"))
}

#[inline]
fn read_signed_varint(data: &[u8], p: &mut usize) -> Result<i64, String> {
    read_varint_res(data, p).map(|v| v as i64)
}

#[inline]
fn read_tag(data: &[u8], p: &mut usize) -> Option<(u32, u8)> {
    let key = read_varint(data, p)?;
    let field = u32::try_from(key >> 3).ok()?;
    let wire = (key & 7) as u8;
    if field == 0 || !matches!(wire, 0 | 1 | 2 | 5) {
        return None;
    }
    Some((field, wire))
}

#[inline]
fn read_len_bytes_res<'a>(data: &'a [u8], p: &mut usize) -> Result<&'a [u8], String> {
    let raw_len = read_varint_res(data, p)?;
    let len = usize::try_from(raw_len).map_err(|_| String::from("protobuf length overflow"))?;
    let end = p
        .checked_add(len)
        .ok_or_else(|| String::from("protobuf slice end overflow"))?;
    if end > data.len() {
        return Err(String::from("truncated protobuf length-delimited field"));
    }
    let slice = &data[*p..end];
    *p = end;
    Ok(slice)
}

#[inline]
fn read_string_res(data: &[u8], p: &mut usize) -> Result<String, String> {
    let slice = read_len_bytes_res(data, p)?;
    Ok(String::from_utf8_lossy(slice).into_owned())
}

#[inline]
fn read_f32_le(data: &[u8], p: &mut usize) -> Result<f32, String> {
    let end = p
        .checked_add(4)
        .ok_or_else(|| String::from("protobuf offset overflow"))?;
    if end > data.len() {
        return Err(String::from("truncated fixed32 field"));
    }
    let v = f32::from_le_bytes([data[*p], data[*p + 1], data[*p + 2], data[*p + 3]]);
    *p = end;
    Ok(v)
}

#[inline]
fn read_f64_le(data: &[u8], p: &mut usize) -> Result<f64, String> {
    let end = p
        .checked_add(8)
        .ok_or_else(|| String::from("protobuf offset overflow"))?;
    if end > data.len() {
        return Err(String::from("truncated fixed64 field"));
    }
    let v = f64::from_le_bytes([
        data[*p],
        data[*p + 1],
        data[*p + 2],
        data[*p + 3],
        data[*p + 4],
        data[*p + 5],
        data[*p + 6],
        data[*p + 7],
    ]);
    *p = end;
    Ok(v)
}

fn read_packed_f32(packed: &[u8], out: &mut Vec<f32>) -> Result<(), String> {
    if !packed.len().is_multiple_of(4) {
        return Err(String::from("misaligned packed f32 slice"));
    }
    out.reserve(packed.len() / 4);
    for c in packed.as_chunks::<4>().0 {
        out.push(f32::from_le_bytes(*c));
    }
    Ok(())
}

fn read_packed_f64(packed: &[u8], out: &mut Vec<f64>) -> Result<(), String> {
    if !packed.len().is_multiple_of(8) {
        return Err(String::from("misaligned packed f64 slice"));
    }
    out.reserve(packed.len() / 8);
    for c in packed.as_chunks::<8>().0 {
        out.push(f64::from_le_bytes(*c));
    }
    Ok(())
}

fn read_packed_i64(packed: &[u8], out: &mut Vec<i64>) -> Result<(), String> {
    let mut p = 0usize;
    while p < packed.len() {
        out.push(read_signed_varint(packed, &mut p)?);
    }
    Ok(())
}

fn read_packed_u64(packed: &[u8], out: &mut Vec<u64>) -> Result<(), String> {
    let mut p = 0usize;
    while p < packed.len() {
        out.push(read_varint_res(packed, &mut p)?);
    }
    Ok(())
}

fn read_packed_i32(packed: &[u8], out: &mut Vec<i32>) -> Result<(), String> {
    let mut p = 0usize;
    while p < packed.len() {
        out.push(read_signed_varint(packed, &mut p)? as i32);
    }
    Ok(())
}

fn skip_field_res(data: &[u8], p: &mut usize, wire: u8) -> Result<(), String> {
    match wire {
        0 => {
            read_varint_res(data, p)?;
            Ok(())
        }
        1 => {
            let end = p
                .checked_add(8)
                .ok_or_else(|| String::from("protobuf offset overflow"))?;
            if end > data.len() {
                return Err(String::from("truncated fixed64 field"));
            }
            *p = end;
            Ok(())
        }
        2 => {
            read_len_bytes_res(data, p)?;
            Ok(())
        }
        5 => {
            let end = p
                .checked_add(4)
                .ok_or_else(|| String::from("protobuf offset overflow"))?;
            if end > data.len() {
                return Err(String::from("truncated fixed32 field"));
            }
            *p = end;
            Ok(())
        }
        _ => Err(String::from("unsupported wire type")),
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod test_builder {
    use alloc::vec::Vec;

    pub fn push_varint(buf: &mut Vec<u8>, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                buf.push(b);
                break;
            }
            buf.push(b | 0x80);
        }
    }

    pub fn push_tag(buf: &mut Vec<u8>, field: u32, wire: u8) {
        push_varint(buf, ((field as u64) << 3) | (wire as u64));
    }

    pub fn push_bytes(buf: &mut Vec<u8>, field: u32, val: &[u8]) {
        push_tag(buf, field, 2);
        push_varint(buf, val.len() as u64);
        buf.extend_from_slice(val);
    }

    pub fn push_str(buf: &mut Vec<u8>, field: u32, s: &str) {
        push_bytes(buf, field, s.as_bytes());
    }

    pub fn push_i64(buf: &mut Vec<u8>, field: u32, v: i64) {
        push_tag(buf, field, 0);
        push_varint(buf, v as u64);
    }

    pub fn push_f32(buf: &mut Vec<u8>, field: u32, v: f32) {
        push_tag(buf, field, 5);
        buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn encode_value_info(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        push_str(&mut out, 1, name);
        out
    }

    pub fn encode_attr_int(name: &str, v: i64) -> Vec<u8> {
        let mut out = Vec::new();
        push_str(&mut out, 1, name);
        push_i64(&mut out, 3, v);
        push_i64(&mut out, 20, 2);
        out
    }

    pub fn encode_attr_ints(name: &str, vals: &[i64]) -> Vec<u8> {
        let mut out = Vec::new();
        push_str(&mut out, 1, name);
        let mut packed = Vec::new();
        for &v in vals {
            push_varint(&mut packed, v as u64);
        }
        push_bytes(&mut out, 8, &packed);
        push_i64(&mut out, 20, 7);
        out
    }

    pub fn encode_attr_float(name: &str, v: f32) -> Vec<u8> {
        let mut out = Vec::new();
        push_str(&mut out, 1, name);
        push_f32(&mut out, 2, v);
        push_i64(&mut out, 20, 1);
        out
    }

    pub fn encode_attr_str(name: &str, v: &str) -> Vec<u8> {
        let mut out = Vec::new();
        push_str(&mut out, 1, name);
        push_str(&mut out, 4, v);
        push_i64(&mut out, 20, 3);
        out
    }

    pub fn encode_attr_tensor(name: &str, tensor_pb: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        push_str(&mut out, 1, name);
        push_bytes(&mut out, 5, tensor_pb);
        push_i64(&mut out, 20, 4);
        out
    }

    pub fn encode_tensor_raw(name: &str, data_type: i32, dims: &[i64], raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &d in dims {
            push_i64(&mut out, 1, d);
        }
        push_i64(&mut out, 2, i64::from(data_type));
        if !name.is_empty() {
            push_str(&mut out, 8, name);
        }
        push_bytes(&mut out, 9, raw);
        out
    }

    pub fn encode_tensor_f32(name: &str, dims: &[i64], data: &[f32]) -> Vec<u8> {
        let mut raw = Vec::with_capacity(data.len() * 4);
        for &v in data {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        encode_tensor_raw(name, 1, dims, &raw)
    }

    pub fn encode_tensor_f16(name: &str, dims: &[i64], data: &[f32]) -> Vec<u8> {
        let mut raw = Vec::with_capacity(data.len() * 2);
        for &v in data {
            raw.extend_from_slice(&super::super::math::f32_to_f16(v).to_le_bytes());
        }
        encode_tensor_raw(name, 10, dims, &raw)
    }

    pub fn encode_tensor_i64(name: &str, dims: &[i64], data: &[i64]) -> Vec<u8> {
        let mut raw = Vec::with_capacity(data.len() * 8);
        for &v in data {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        encode_tensor_raw(name, 7, dims, &raw)
    }

    pub fn encode_tensor_i8(name: &str, dims: &[i64], data: &[i8]) -> Vec<u8> {
        let raw: Vec<u8> = data.iter().map(|&v| v as u8).collect();
        encode_tensor_raw(name, 3, dims, &raw)
    }

    pub fn encode_tensor_u8(name: &str, dims: &[i64], data: &[u8]) -> Vec<u8> {
        encode_tensor_raw(name, 2, dims, data)
    }

    pub fn encode_node(
        op_type: &str,
        name: &str,
        inputs: &[&str],
        outputs: &[&str],
        attrs: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        for inp in inputs {
            push_str(&mut out, 1, inp);
        }
        for outp in outputs {
            push_str(&mut out, 2, outp);
        }
        if !name.is_empty() {
            push_str(&mut out, 3, name);
        }
        push_str(&mut out, 4, op_type);
        for a in attrs {
            push_bytes(&mut out, 5, a);
        }
        out
    }

    pub fn encode_model(
        opset: i64,
        inputs: &[&str],
        outputs: &[&str],
        initializers: &[Vec<u8>],
        nodes: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut graph = Vec::new();
        for n in nodes {
            push_bytes(&mut graph, 1, n);
        }
        push_str(&mut graph, 2, "test_graph");
        for init in initializers {
            push_bytes(&mut graph, 5, init);
        }
        for inp in inputs {
            push_bytes(&mut graph, 11, &encode_value_info(inp));
        }
        for outp in outputs {
            push_bytes(&mut graph, 12, &encode_value_info(outp));
        }

        let mut opset_pb = Vec::new();
        push_str(&mut opset_pb, 1, "");
        push_i64(&mut opset_pb, 2, opset);

        let mut model = Vec::new();
        push_i64(&mut model, 1, 7);
        push_str(&mut model, 2, "rgy-test");
        push_bytes(&mut model, 7, &graph);
        push_bytes(&mut model, 8, &opset_pb);
        model
    }
}

#[cfg(test)]
mod tests {
    use super::test_builder::*;
    use super::*;

    #[test]
    fn parses_real_multilingual_ltr_v1_onnx_header_and_weights() {
        let bytes = include_bytes!("../../../../assets/models/multilingual_ltr_v1.onnx");
        let model = parse_model_bytes(bytes).expect("multilingual_ltr_v1.onnx parses");
        assert_eq!(model.ir_version, 7);
        assert_eq!(model.opset_version, 13);
        assert_eq!(model.graph.inputs, ["features"]);
        assert_eq!(model.graph.outputs, ["score"]);
        assert_eq!(model.graph.initializers.len(), 4);
        assert_eq!(model.graph.nodes.len(), 5);
    }

    #[test]
    fn rejects_invalid_or_truncated_onnx_bytes() {
        assert!(parse_model_bytes(b"").is_err());
        assert!(parse_model_bytes(b"not an onnx protobuf").is_err());
        let valid = encode_model(
            13,
            &["x"],
            &["y"],
            &[],
            &[encode_node("Identity", "id", &["x"], &["y"], &[])],
        );
        assert!(parse_model_bytes(&valid[..valid.len() / 2]).is_err());
    }
}
