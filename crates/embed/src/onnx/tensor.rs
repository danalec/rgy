// SPDX-License-Identifier: AGPL-3.0-only

//! Typed `#![no_std]` tensors and NumPy/ONNX multidirectional broadcasting.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::math::{bf16_to_f32, f16_to_f32, f32_to_bf16, f32_to_f16};

/// Element scalar type matching ONNX `TensorProto.DataType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DType {
    F32,
    F16,
    BF16,
    F64,
    I64,
    I32,
    I8,
    U8,
    Bool,
}

impl DType {
    /// Decode an ONNX `TensorProto.DataType` integer code.
    pub fn from_onnx(code: i32) -> Option<Self> {
        match code {
            1 => Some(Self::F32),
            2 => Some(Self::U8),
            3 => Some(Self::I8),
            6 => Some(Self::I32),
            7 => Some(Self::I64),
            9 => Some(Self::Bool),
            10 => Some(Self::F16),
            11 => Some(Self::F64),
            16 => Some(Self::BF16),
            _ => None,
        }
    }

    /// Encode to ONNX `TensorProto.DataType`.
    pub fn to_onnx(self) -> i32 {
        match self {
            Self::F32 => 1,
            Self::U8 => 2,
            Self::I8 => 3,
            Self::I32 => 6,
            Self::I64 => 7,
            Self::Bool => 9,
            Self::F16 => 10,
            Self::F64 => 11,
            Self::BF16 => 16,
        }
    }

    /// Byte size per element.
    pub fn byte_size(self) -> usize {
        match self {
            Self::I8 | Self::U8 | Self::Bool => 1,
            Self::F16 | Self::BF16 => 2,
            Self::F32 | Self::I32 => 4,
            Self::F64 | Self::I64 => 8,
        }
    }
}

/// Owned typed tensor storage.
#[derive(Debug, Clone)]
pub enum TensorData {
    F32(Vec<f32>),
    F16(Vec<u16>),
    BF16(Vec<u16>),
    F64(Vec<f64>),
    I64(Vec<i64>),
    I32(Vec<i32>),
    I8(Vec<i8>),
    U8(Vec<u8>),
    Bool(Vec<bool>),
}

impl TensorData {
    pub fn empty(dtype: DType) -> Self {
        match dtype {
            DType::F32 => Self::F32(Vec::new()),
            DType::F16 => Self::F16(Vec::new()),
            DType::BF16 => Self::BF16(Vec::new()),
            DType::F64 => Self::F64(Vec::new()),
            DType::I64 => Self::I64(Vec::new()),
            DType::I32 => Self::I32(Vec::new()),
            DType::I8 => Self::I8(Vec::new()),
            DType::U8 => Self::U8(Vec::new()),
            DType::Bool => Self::Bool(Vec::new()),
        }
    }

    pub fn dtype(&self) -> DType {
        match self {
            Self::F32(_) => DType::F32,
            Self::F16(_) => DType::F16,
            Self::BF16(_) => DType::BF16,
            Self::F64(_) => DType::F64,
            Self::I64(_) => DType::I64,
            Self::I32(_) => DType::I32,
            Self::I8(_) => DType::I8,
            Self::U8(_) => DType::U8,
            Self::Bool(_) => DType::Bool,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::F32(v) => v.len(),
            Self::F16(v) | Self::BF16(v) => v.len(),
            Self::F64(v) => v.len(),
            Self::I64(v) => v.len(),
            Self::I32(v) => v.len(),
            Self::I8(v) => v.len(),
            Self::U8(v) => v.len(),
            Self::Bool(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Owned dense tensor with row-major layout.
#[derive(Debug, Clone)]
pub struct Tensor {
    pub shape: Vec<usize>,
    pub data: TensorData,
}

impl Tensor {
    pub fn from_f32(shape: Vec<usize>, data: Vec<f32>) -> Result<Self, String> {
        Self::new(shape, TensorData::F32(data))
    }

    pub fn from_i64(shape: Vec<usize>, data: Vec<i64>) -> Result<Self, String> {
        Self::new(shape, TensorData::I64(data))
    }

    pub fn new(shape: Vec<usize>, data: TensorData) -> Result<Self, String> {
        let numel = checked_numel(&shape)?;
        if data.len() != numel {
            return Err(format!(
                "tensor shape {:?} expects {numel} elements, got {}",
                shape,
                data.len()
            ));
        }
        Ok(Self { shape, data })
    }

    #[inline]
    pub fn dtype(&self) -> DType {
        self.data.dtype()
    }

    #[inline]
    pub fn ndim(&self) -> usize {
        self.shape.len()
    }

    #[inline]
    pub fn numel(&self) -> usize {
        self.data.len()
    }

    pub fn as_f32(&self) -> Result<&[f32], String> {
        match &self.data {
            TensorData::F32(v) => Ok(v),
            _ => Err(format!("expected F32 tensor, got {:?}", self.dtype())),
        }
    }

    pub fn as_i64(&self) -> Result<&[i64], String> {
        match &self.data {
            TensorData::I64(v) => Ok(v),
            _ => Err(format!("expected I64 tensor, got {:?}", self.dtype())),
        }
    }

    pub fn to_f32_vec(&self) -> Result<Vec<f32>, String> {
        Ok(match &self.data {
            TensorData::F32(v) => v.clone(),
            TensorData::F16(v) => v.iter().map(|&b| f16_to_f32(b)).collect(),
            TensorData::BF16(v) => v.iter().map(|&b| bf16_to_f32(b)).collect(),
            TensorData::F64(v) => v.iter().map(|&x| x as f32).collect(),
            TensorData::I64(v) => v.iter().map(|&x| x as f32).collect(),
            TensorData::I32(v) => v.iter().map(|&x| x as f32).collect(),
            TensorData::I8(v) => v.iter().map(|&x| x as f32).collect(),
            TensorData::U8(v) => v.iter().map(|&x| x as f32).collect(),
            TensorData::Bool(v) => v.iter().map(|&x| if x { 1.0 } else { 0.0 }).collect(),
        })
    }

    pub fn to_i64_vec(&self) -> Result<Vec<i64>, String> {
        Ok(match &self.data {
            TensorData::I64(v) => v.clone(),
            TensorData::I32(v) => v.iter().map(|&x| i64::from(x)).collect(),
            TensorData::I8(v) => v.iter().map(|&x| i64::from(x)).collect(),
            TensorData::U8(v) => v.iter().map(|&x| i64::from(x)).collect(),
            TensorData::Bool(v) => v.iter().map(|&x| i64::from(x)).collect(),
            TensorData::F32(v) => v.iter().map(|&x| x as i64).collect(),
            TensorData::F16(v) => v.iter().map(|&b| f16_to_f32(b) as i64).collect(),
            TensorData::BF16(v) => v.iter().map(|&b| bf16_to_f32(b) as i64).collect(),
            TensorData::F64(v) => v.iter().map(|&x| x as i64).collect(),
        })
    }

    pub fn to_bool_vec(&self) -> Vec<bool> {
        match &self.data {
            TensorData::Bool(v) => v.clone(),
            TensorData::F32(v) => v.iter().map(|&x| x != 0.0).collect(),
            TensorData::F16(v) => v.iter().map(|&b| f16_to_f32(b) != 0.0).collect(),
            TensorData::BF16(v) => v.iter().map(|&b| bf16_to_f32(b) != 0.0).collect(),
            TensorData::F64(v) => v.iter().map(|&x| x != 0.0).collect(),
            TensorData::I64(v) => v.iter().map(|&x| x != 0).collect(),
            TensorData::I32(v) => v.iter().map(|&x| x != 0).collect(),
            TensorData::I8(v) => v.iter().map(|&x| x != 0).collect(),
            TensorData::U8(v) => v.iter().map(|&x| x != 0).collect(),
        }
    }

    pub fn cast(&self, to: DType) -> Result<Tensor, String> {
        if self.dtype() == to {
            return Ok(self.clone());
        }
        let data = match to {
            DType::F32 => TensorData::F32(self.to_f32_vec()?),
            DType::F16 => TensorData::F16(self.to_f32_vec()?.into_iter().map(f32_to_f16).collect()),
            DType::BF16 => {
                TensorData::BF16(self.to_f32_vec()?.into_iter().map(f32_to_bf16).collect())
            }
            DType::F64 => {
                let v: Vec<f64> = match &self.data {
                    TensorData::F64(v) => v.clone(),
                    _ => self.to_f32_vec()?.into_iter().map(f64::from).collect(),
                };
                TensorData::F64(v)
            }
            DType::I64 => TensorData::I64(self.to_i64_vec()?),
            DType::I32 => {
                TensorData::I32(self.to_i64_vec()?.into_iter().map(|x| x as i32).collect())
            }
            DType::I8 => TensorData::I8(self.to_i64_vec()?.into_iter().map(|x| x as i8).collect()),
            DType::U8 => TensorData::U8(self.to_i64_vec()?.into_iter().map(|x| x as u8).collect()),
            DType::Bool => TensorData::Bool(self.to_bool_vec()),
        };
        Ok(Tensor {
            shape: self.shape.clone(),
            data,
        })
    }
}

#[inline]
pub fn checked_numel(shape: &[usize]) -> Result<usize, String> {
    let mut n = 1usize;
    for &d in shape {
        n = n
            .checked_mul(d)
            .ok_or_else(|| String::from("tensor element count overflow"))?;
    }
    Ok(n)
}

#[inline]
pub fn normalize_axis(axis: i64, ndim: usize) -> Result<usize, String> {
    let rank = ndim as i64;
    let a = if axis < 0 { axis + rank } else { axis };
    if a < 0 || a >= rank {
        return Err(format!("axis {axis} out of range for rank {ndim}"));
    }
    Ok(a as usize)
}

pub fn row_major_strides(shape: &[usize]) -> Vec<usize> {
    let mut strides = vec![1usize; shape.len()];
    let mut acc = 1usize;
    for i in (0..shape.len()).rev() {
        strides[i] = acc;
        acc = acc.saturating_mul(shape[i]);
    }
    strides
}

/// Compute NumPy-style broadcast shape from two shapes.
pub fn broadcast_shape(a: &[usize], b: &[usize]) -> Result<Vec<usize>, String> {
    let rank = a.len().max(b.len());
    let mut out = vec![1usize; rank];
    for i in 0..rank {
        let da = if i < rank - a.len() {
            1
        } else {
            a[i - (rank - a.len())]
        };
        let db = if i < rank - b.len() {
            1
        } else {
            b[i - (rank - b.len())]
        };
        if da == db || da == 1 || db == 1 {
            out[i] = if da == 1 { db } else { da };
        } else {
            return Err(format!("incompatible broadcast shapes {a:?} and {b:?}"));
        }
    }
    Ok(out)
}

/// Precomputed broadcast strides matching an output shape `out_shape`.
pub fn broadcast_strides(src_shape: &[usize], out_shape: &[usize]) -> Vec<usize> {
    let src_strides = row_major_strides(src_shape);
    let rank = out_shape.len();
    let pad = rank - src_shape.len();
    let mut out = vec![0usize; rank];
    for i in 0..src_shape.len() {
        out[pad + i] = if src_shape[i] == 1 { 0 } else { src_strides[i] };
    }
    out
}

/// Apply an elementwise `f32` binary op with fast paths for contiguous,
/// scalar, and last-axis bias patterns.
pub fn binary_f32<F: Fn(f32, f32) -> f32>(
    a: &[f32],
    a_shape: &[usize],
    b: &[f32],
    b_shape: &[usize],
    op: F,
) -> Result<(Vec<usize>, Vec<f32>), String> {
    if a_shape == b_shape {
        let out: Vec<f32> = a.iter().zip(b.iter()).map(|(&x, &y)| op(x, y)).collect();
        return Ok((a_shape.to_vec(), out));
    }
    if b.len() == 1
        && (b_shape.is_empty() || b_shape.iter().all(|&d| d == 1))
        && a_shape.len() >= b_shape.len()
    {
        let bv = b[0];
        let out: Vec<f32> = a.iter().map(|&x| op(x, bv)).collect();
        return Ok((a_shape.to_vec(), out));
    }
    if a.len() == 1
        && (a_shape.is_empty() || a_shape.iter().all(|&d| d == 1))
        && b_shape.len() >= a_shape.len()
    {
        let av = a[0];
        let out: Vec<f32> = b.iter().map(|&y| op(av, y)).collect();
        return Ok((b_shape.to_vec(), out));
    }
    // Fast path: bias addition/mul on the last axis ([M, N] op [N]).
    if b_shape.len() == 1 && a_shape.last().copied() == Some(b_shape[0]) && b_shape[0] > 0 {
        let n = b_shape[0];
        let mut out = Vec::with_capacity(a.len());
        for row in a.chunks_exact(n) {
            for (&x, &y) in row.iter().zip(b.iter()) {
                out.push(op(x, y));
            }
        }
        return Ok((a_shape.to_vec(), out));
    }

    let out_shape = broadcast_shape(a_shape, b_shape)?;
    let numel = checked_numel(&out_shape)?;
    if numel == 0 {
        return Ok((out_shape, Vec::new()));
    }
    let sa = broadcast_strides(a_shape, &out_shape);
    let sb = broadcast_strides(b_shape, &out_shape);
    let rank = out_shape.len();
    let mut coords = vec![0usize; rank];
    let mut out = Vec::with_capacity(numel);
    let mut ia = 0usize;
    let mut ib = 0usize;

    for _ in 0..numel {
        out.push(op(a[ia], b[ib]));
        for d in (0..rank).rev() {
            coords[d] += 1;
            if coords[d] < out_shape[d] {
                ia += sa[d];
                ib += sb[d];
                break;
            }
            ia -= (coords[d] - 1) * sa[d];
            ib -= (coords[d] - 1) * sb[d];
            coords[d] = 0;
        }
    }
    Ok((out_shape, out))
}

/// General broadcast helper for any Copy scalar type and output type `U`.
pub fn binary_generic<T: Copy, U, F: Fn(T, T) -> U>(
    a: &[T],
    a_shape: &[usize],
    b: &[T],
    b_shape: &[usize],
    op: F,
) -> Result<(Vec<usize>, Vec<U>), String> {
    if a_shape == b_shape {
        let out = a.iter().zip(b.iter()).map(|(&x, &y)| op(x, y)).collect();
        return Ok((a_shape.to_vec(), out));
    }
    if b.len() == 1
        && (b_shape.is_empty() || b_shape.iter().all(|&d| d == 1))
        && a_shape.len() >= b_shape.len()
    {
        let bv = b[0];
        let out = a.iter().map(|&x| op(x, bv)).collect();
        return Ok((a_shape.to_vec(), out));
    }
    if a.len() == 1
        && (a_shape.is_empty() || a_shape.iter().all(|&d| d == 1))
        && b_shape.len() >= a_shape.len()
    {
        let av = a[0];
        let out = b.iter().map(|&y| op(av, y)).collect();
        return Ok((b_shape.to_vec(), out));
    }
    let out_shape = broadcast_shape(a_shape, b_shape)?;
    let numel = checked_numel(&out_shape)?;
    if numel == 0 {
        return Ok((out_shape, Vec::new()));
    }
    let sa = broadcast_strides(a_shape, &out_shape);
    let sb = broadcast_strides(b_shape, &out_shape);
    let rank = out_shape.len();
    let mut coords = vec![0usize; rank];
    let mut out = Vec::with_capacity(numel);
    let mut ia = 0usize;
    let mut ib = 0usize;
    for _ in 0..numel {
        out.push(op(a[ia], b[ib]));
        for d in (0..rank).rev() {
            coords[d] += 1;
            if coords[d] < out_shape[d] {
                ia += sa[d];
                ib += sb[d];
                break;
            }
            ia -= (coords[d] - 1) * sa[d];
            ib -= (coords[d] - 1) * sb[d];
            coords[d] = 0;
        }
    }
    Ok((out_shape, out))
}
