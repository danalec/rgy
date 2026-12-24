// SPDX-License-Identifier: AGPL-3.0-only

//! Which build of rgy this machine runs: `portable`, `avx2` or `znver4`.
//!
//! **Why this module exists.** The release builds the tree three ways for
//! x86_64: for the baseline every CPU runs (`portable`), for the x86-64-v3
//! level (`avx2`), and for Zen 4 (`znver4`). The two tuned ones do not
//! start on a CPU without their instructions, and a person cannot be asked
//! which one theirs is. So the portable build answers for the machine:
//! `searchctl --cpu` prints this module's word, and whoever installs — the
//! one-line installers, the Windows installer, the Scoop manifest — puts
//! the build it names where the command will be found.
//!
//! **The rule** is the one the source builds already use (`rgy-search-git`
//! on the AUR, `rgy-git` on Scoop). An AMD CPU of family 0x19 or later —
//! Zen 4 and after — that carries the AVX-512 set Zen 4 has runs `znver4`.
//! Any CPU with the x86-64-v3 set runs `avx2`. Everything else runs
//! `portable`. The generic AVX-512 build (`x86-64-v4`) is never chosen:
//! measured 2026-11-28, it gained no more over the AVX-2 build than the
//! noise of the measurement (the AVX-2 build and the Zen 4 one gained 0.4%
//! to 9.5% over the portable build on a cold name query, and nothing warm
//! or in content search).
//!
//! **How it is asked.** CPUID for the feature bits and XGETBV for the
//! register state the operating system saves, written by hand:
//! `std::arch::is_x86_feature_detected!` lives in `std`, and this crate is
//! `no_std`. A feature bit alone is not a permission to run the
//! instruction — on a kernel that does not save the register state the
//! instruction traps — so the OS's part of the answer is read too.
//! `rgx-core`'s `detect.rs` is the precedent.
//!
//! **The probe and the rule are apart**, so each is tested its own way:
//! the rule against CPUs that are not on this desk, the probe against the
//! standard library's on the machine the test runs on.

/// One of the three builds the release makes for x86_64.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// The baseline: every x86_64 CPU runs it.
    Portable,
    /// The x86-64-v3 level: AVX, AVX2, FMA, BMI, and the rest.
    Avx2,
    /// Zen 4: the AVX-512 set AMD introduced with it.
    Znver4,
}

impl Tier {
    /// The three tiers, from the one every CPU runs to the narrowest.
    pub const ALL: [Tier; 3] = [Tier::Portable, Tier::Avx2, Tier::Znver4];

    /// The word `searchctl --cpu` prints, and the name of the folder the
    /// tuned binaries live in inside an archive that carries the builds.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Tier::Portable => "portable",
            Tier::Avx2 => "avx2",
            Tier::Znver4 => "znver4",
        }
    }

    /// The tier a word names, whatever its case; `None` for any other word.
    #[must_use]
    pub fn parse(word: &str) -> Option<Tier> {
        Tier::ALL
            .into_iter()
            .find(|tier| word.eq_ignore_ascii_case(tier.name()))
    }
}

/// What the CPU said about itself: the probe's answer, and the rule's input.
///
/// It is plain data so that the rule can be tested on CPUs that do not
/// exist: a Zen 3 with AVX-512, an Intel with the Zen 4 set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cpu {
    /// The vendor string is `AuthenticAMD`.
    pub authentic_amd: bool,
    /// The CPU family, as the extended one: 0x17 for Zen 3, 0x19 for Zen 4.
    pub family: u32,
    /// Every instruction of the x86-64-v3 level, with the YMM state saved
    /// by the operating system.
    pub v3: bool,
    /// The AVX-512 set Zen 4 carries, with the ZMM states saved.
    pub zen_avx512: bool,
}

/// The rule, on what the CPU said.
#[must_use]
pub fn decide(cpu: Cpu) -> Tier {
    if cpu.authentic_amd && cpu.family >= 0x19 && cpu.zen_avx512 {
        Tier::Znver4
    } else if cpu.v3 {
        Tier::Avx2
    } else {
        Tier::Portable
    }
}

/// The build this machine runs.
#[must_use]
pub fn tier() -> Tier {
    decide(probe())
}

/// What this CPU says about itself; nothing, where there is no CPUID.
fn probe() -> Cpu {
    #[cfg(target_arch = "x86_64")]
    {
        x86::probe()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        Cpu::default()
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::Cpu;
    use core::arch::x86_64::{__cpuid, __cpuid_count, CpuidResult};

    /// MSRV 1.89 still marks `__cpuid` / `__cpuid_count` unsafe even though
    /// newer compilers made them safe on x86_64.
    #[allow(unused_unsafe)]
    fn cpuid(leaf: u32) -> CpuidResult {
        // SAFETY: CPUID is always available on x86_64, and an unimplemented
        // leaf returns zeros.
        unsafe { __cpuid(leaf) }
    }

    #[allow(unused_unsafe)]
    fn cpuid_count(leaf: u32, sub_leaf: u32) -> CpuidResult {
        // SAFETY: CPUID is always available on x86_64, and an unimplemented
        // leaf or sub-leaf returns zeros.
        unsafe { __cpuid_count(leaf, sub_leaf) }
    }

    /// `CPUID.(EAX=1):ECX[27]`: the OS saves the extended register state on
    /// a context switch, and XGETBV can be read.
    ///
    /// CPUID is a safe call on every x86_64 CPU, and a leaf the CPU does
    /// not have answers zeros — a "no" to every bit asked of it.
    fn osxsave() -> bool {
        cpuid(1).ecx & (1 << 27) != 0
    }

    /// Read `XCR0`, the set of register states the OS saves.
    ///
    /// # Safety
    ///
    /// Requires OSXSAVE, which the caller must have established: without it
    /// the instruction faults, and a CPU that sets the bit has XSAVE.
    #[target_feature(enable = "xsave")]
    unsafe fn xcr0() -> u64 {
        // SAFETY: the target feature is this function's contract.
        unsafe { core::arch::x86_64::_xgetbv(0) }
    }

    /// `XCR0[2:1]`: the OS saves the YMM half of the registers.
    fn ymm_saved() -> bool {
        if !osxsave() {
            return false;
        }
        // SAFETY: OSXSAVE was just read as set, which is the precondition.
        (unsafe { xcr0() } & 0b110) == 0b110
    }

    /// `XCR0[7:5]` on top of `XCR0[2:1]`: the opmask, the high halves of the
    /// ZMM registers and the sixteen ZMM registers, which the AVX-512
    /// instructions add to the YMM state.
    fn zmm_saved() -> bool {
        if !osxsave() {
            return false;
        }
        // SAFETY: OSXSAVE was just read as set, which is the precondition.
        (unsafe { xcr0() } & 0b1110_0110) == 0b1110_0110
    }

    /// `CPUID.(EAX=0x80000001):ECX[5]`: LZCNT. The leaf is asked for only
    /// when the CPU says it has it.
    fn lzcnt() -> bool {
        let largest = cpuid(0x8000_0000).eax;
        largest >= 0x8000_0001 && cpuid(0x8000_0001).ecx & (1 << 5) != 0
    }

    pub(super) fn probe() -> Cpu {
        let vendor = cpuid(0);
        // "AuthenticAMD", as the three registers spell a vendor's string:
        // EBX its first four bytes, EDX the next four, ECX the last four.
        let authentic_amd =
            vendor.ebx == 0x6874_7541 && vendor.edx == 0x6974_6e65 && vendor.ecx == 0x444d_4163;
        let leaf1 = cpuid(1);
        let base_family = (leaf1.eax >> 8) & 0xF;
        let family = if base_family == 0xF {
            base_family + ((leaf1.eax >> 20) & 0xFF)
        } else {
            base_family
        };
        let e1 = leaf1.ecx;
        // Leaf 7 is on every x86_64 CPU that has AVX; one without it fails
        // on the leaf-1 bits first.
        let e7 = cpuid_count(7, 0);
        let v3 = e1 & (1 << 9) != 0       // SSSE3
            && e1 & (1 << 19) != 0        // SSE4.1
            && e1 & (1 << 20) != 0        // SSE4.2
            && e1 & (1 << 12) != 0        // FMA
            && e1 & (1 << 22) != 0        // MOVBE
            && e1 & (1 << 29) != 0        // F16C
            && e1 & (1 << 26) != 0        // XSAVE
            && e1 & (1 << 28) != 0        // AVX
            && e7.ebx & (1 << 3) != 0     // BMI1
            && e7.ebx & (1 << 5) != 0     // AVX2
            && e7.ebx & (1 << 8) != 0     // BMI2
            && lzcnt()
            && ymm_saved();
        // The AVX-512 set Zen 4 carries. Sub-leaf 1 is where BF16 lives;
        // a CPU without the leaf answers zeros there, and fails on it.
        let e7s1 = cpuid_count(7, 1);
        let zen_avx512 = e7.ebx & (1 << 16) != 0    // AVX512F
            && e7.ebx & (1 << 17) != 0    // AVX512DQ
            && e7.ebx & (1 << 28) != 0    // AVX512CD
            && e7.ebx & (1 << 30) != 0    // AVX512BW
            && e7.ebx & (1 << 31) != 0    // AVX512VL
            && e7.ecx & (1 << 1) != 0     // AVX512VBMI
            && e7.ecx & (1 << 6) != 0     // AVX512VBMI2
            && e7.ecx & (1 << 8) != 0     // GFNI
            && e7.ecx & (1 << 9) != 0     // VAES
            && e7.ecx & (1 << 10) != 0    // VPCLMULQDQ
            && e7.ecx & (1 << 11) != 0    // AVX512VNNI
            && e7.ecx & (1 << 12) != 0    // AVX512BITALG
            && e7.ecx & (1 << 14) != 0    // AVX512VPOPCNTDQ
            && e7s1.eax & (1 << 5) != 0   // AVX512BF16
            && zmm_saved();
        Cpu {
            authentic_amd,
            family,
            v3,
            zen_avx512,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cpu, Tier, decide};

    fn cpu(authentic_amd: bool, family: u32, v3: bool, zen_avx512: bool) -> Cpu {
        Cpu {
            authentic_amd,
            family,
            v3,
            zen_avx512,
        }
    }

    /// A Zen 4 or later, with the set its build was made for.
    #[test]
    fn an_amd_of_family_19_with_the_zen4_set_runs_the_zen4_build() {
        assert_eq!(decide(cpu(true, 0x19, true, true)), Tier::Znver4);
        assert_eq!(decide(cpu(true, 0x1A, true, true)), Tier::Znver4);
    }

    /// The AVX-512 set is not what decides: the vendor and the family are.
    /// An Intel CPU with AVX-512 runs the AVX-2 build, which is the portable
    /// member of that family and the one measured against.
    #[test]
    fn an_intel_with_avx512_runs_the_avx2_build() {
        assert_eq!(decide(cpu(false, 6, true, true)), Tier::Avx2);
    }

    /// Zen 3 and before have no AVX-512: the AVX-2 build, when they have
    /// the v3 set at all.
    #[test]
    fn an_amd_before_zen4_runs_the_avx2_build() {
        assert_eq!(decide(cpu(true, 0x17, true, false)), Tier::Avx2);
        assert_eq!(decide(cpu(true, 0x15, false, false)), Tier::Portable);
    }

    /// A CPU of the right family that is missing one instruction of the set
    /// is not given the build: the rule is all three facts or none.
    #[test]
    fn an_amd_of_the_family_without_the_whole_set_runs_the_avx2_build() {
        assert_eq!(decide(cpu(true, 0x19, true, false)), Tier::Avx2);
    }

    #[test]
    fn a_cpu_without_the_v3_set_is_portable_whatever_else_it_says() {
        assert_eq!(decide(Cpu::default()), Tier::Portable);
        assert_eq!(decide(cpu(true, 0x19, false, false)), Tier::Portable);
    }

    /// The word is the folder name and the installer's option value, so it
    /// has to come back as the same tier.
    #[test]
    fn the_names_round_trip() {
        for tier in Tier::ALL {
            assert_eq!(Tier::parse(tier.name()), Some(tier));
            let upper = tier.name().to_ascii_uppercase();
            assert_eq!(Tier::parse(&upper), Some(tier));
        }
        assert_eq!(Tier::parse(" AVX2"), None);
        assert_eq!(Tier::parse("x86-64-v3"), None);
        assert_eq!(Tier::parse("avx512"), None);
        assert_eq!(Tier::parse(""), None);
        assert_eq!(Tier::ALL.map(Tier::name), ["portable", "avx2", "znver4"]);
    }
}

/// The probe against the standard library's, which is what makes it trusted
/// rather than read out of a manual. The macro lives in `std`: the tests
/// stand down with the feature, as a test of a std-only thing does.
#[cfg(all(test, feature = "std", target_arch = "x86_64"))]
mod std_tests {
    use super::{Cpu, Tier, probe, tier};

    fn by_the_standard_library() -> Cpu {
        // Spelled out, call by call: the standard library's macro knows a
        // feature by the literal it is given, and a literal handed to it
        // through another macro is a name it does not know.
        let v3 = std::is_x86_feature_detected!("ssse3")
            && std::is_x86_feature_detected!("sse4.1")
            && std::is_x86_feature_detected!("sse4.2")
            && std::is_x86_feature_detected!("fma")
            && std::is_x86_feature_detected!("movbe")
            && std::is_x86_feature_detected!("f16c")
            && std::is_x86_feature_detected!("avx")
            && std::is_x86_feature_detected!("bmi1")
            && std::is_x86_feature_detected!("avx2")
            && std::is_x86_feature_detected!("bmi2")
            && std::is_x86_feature_detected!("lzcnt");
        let zen_avx512 = std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512dq")
            && std::is_x86_feature_detected!("avx512cd")
            && std::is_x86_feature_detected!("avx512bw")
            && std::is_x86_feature_detected!("avx512vl")
            && std::is_x86_feature_detected!("avx512vbmi")
            && std::is_x86_feature_detected!("avx512vbmi2")
            && std::is_x86_feature_detected!("gfni")
            && std::is_x86_feature_detected!("vaes")
            && std::is_x86_feature_detected!("vpclmulqdq")
            && std::is_x86_feature_detected!("avx512vnni")
            && std::is_x86_feature_detected!("avx512bitalg")
            && std::is_x86_feature_detected!("avx512vpopcntdq")
            && std::is_x86_feature_detected!("avx512bf16");
        Cpu {
            v3,
            zen_avx512,
            // The macro does not read the vendor; this test compares the
            // two feature answers, and the rule is tested above.
            authentic_amd: false,
            family: 0,
        }
    }

    #[test]
    fn the_probe_agrees_with_the_standard_library() {
        let ours = probe();
        let theirs = by_the_standard_library();
        assert_eq!(ours.v3, theirs.v3, "the x86-64-v3 set, by CPUID and by std");
        assert_eq!(
            ours.zen_avx512, theirs.zen_avx512,
            "the Zen 4 AVX-512 set, by CPUID and by std"
        );
    }

    /// The answer the installers act on is one of the three, and on a CPU
    /// without the v3 set it is the portable one.
    #[test]
    fn the_tier_of_this_machine_is_a_tier() {
        assert!(Tier::parse(tier().name()).is_some());
        let cpu = probe();
        if !cpu.v3 {
            assert_eq!(tier(), Tier::Portable);
        }
    }
}
