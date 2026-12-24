// SPDX-License-Identifier: AGPL-3.0-only

//! The compute-backend selection.
//!
//! The design (§9.6) names three backends: `CpuSimd` (the default),
//! `Vulkan` (a compute shader for the coarse ANN scoring and the batch
//! embed) and `OrtGpu`. They are chosen by configuration and are **never
//! required** — a GPU-required product is an explicit non-goal.
//!
//! What this module owns is the *selection*: which backend a run uses,
//! and the rule that the CPU is always there. It does not own a driver, a
//! shader or a device enumeration, and it does not need one: the SIMD
//! kernels live in `rgy-ann`, the runtime lives behind the `onnx` seam,
//! and this crate only has to say which one a configuration asked for.
//!
//! The accelerator is behind the `gpu` feature so a default build cannot
//! even mention it.

/// The backend a run uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComputeBackend {
    /// The CPU, with whatever SIMD the host has. The default, and the
    /// only backend a build without the `gpu` feature can name.
    #[default]
    CpuSimd,
    /// A Vulkan compute shader. Opt-in.
    Vulkan,
    /// The ONNX Runtime's own GPU provider. Opt-in.
    OrtGpu,
}

impl ComputeBackend {
    /// The name the configuration and the status line use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CpuSimd => "cpu-simd",
            Self::Vulkan => "vulkan",
            Self::OrtGpu => "ort-gpu",
        }
    }

    /// Whether this backend is the CPU one.
    pub fn is_cpu(self) -> bool {
        matches!(self, Self::CpuSimd)
    }

    /// The backend a configuration name asks for.
    ///
    /// An unknown name is refused and the CPU is used: a typo in a
    /// configuration must not silently change the hardware a run uses.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "cpu" | "cpu-simd" => Some(Self::CpuSimd),
            "vulkan" => Some(Self::Vulkan),
            "ort-gpu" | "gpu" => Some(Self::OrtGpu),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CPU is the default, and it is never optional.
    #[test]
    fn the_cpu_is_the_default() {
        assert_eq!(ComputeBackend::default(), ComputeBackend::CpuSimd);
        assert!(ComputeBackend::CpuSimd.is_cpu());
        assert!(!ComputeBackend::Vulkan.is_cpu());
        assert!(!ComputeBackend::OrtGpu.is_cpu());
    }

    /// The names round-trip, and an unknown name is refused.
    #[test]
    fn the_names_round_trip() {
        for backend in [
            ComputeBackend::CpuSimd,
            ComputeBackend::Vulkan,
            ComputeBackend::OrtGpu,
        ] {
            assert_eq!(ComputeBackend::from_name(backend.as_str()), Some(backend));
        }
        assert_eq!(
            ComputeBackend::from_name("cpu"),
            Some(ComputeBackend::CpuSimd)
        );
        assert_eq!(ComputeBackend::from_name("cuda"), None);
    }
}
