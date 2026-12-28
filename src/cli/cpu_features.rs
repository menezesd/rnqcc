//! The x86 instruction sets that `-m` options and `-march=` allow, and the
//! macros that announce them.
use rnqcc::target::{Arch, Target, TargetOs};
use std::collections::BTreeSet;
use std::ffi::OsString;

/// Every extension with intrinsics in the built-in headers: its option, its
/// macro, and the extension it builds on.
const EXTENSIONS: &[(&str, &str, Option<&str>)] = &[
    ("sse", "__SSE__", None),
    ("sse2", "__SSE2__", Some("sse")),
    ("sse3", "__SSE3__", Some("sse2")),
    ("ssse3", "__SSSE3__", Some("sse3")),
    ("sse4.1", "__SSE4_1__", Some("ssse3")),
    ("sse4.2", "__SSE4_2__", Some("sse4.1")),
    ("avx", "__AVX__", Some("sse4.2")),
    ("avx2", "__AVX2__", Some("avx")),
    ("fma", "__FMA__", Some("avx")),
    ("f16c", "__F16C__", Some("avx")),
    ("aes", "__AES__", Some("sse2")),
    ("pclmul", "__PCLMUL__", Some("sse2")),
    ("popcnt", "__POPCNT__", None),
    ("lzcnt", "__LZCNT__", None),
    ("bmi", "__BMI__", None),
    ("bmi2", "__BMI2__", None),
];

/// Enable `name` and what it builds on.
fn enable(enabled: &mut BTreeSet<&'static str>, name: &str) -> bool {
    let mut next = Some(name);
    let mut known = false;
    while let Some(&(name, _, base)) =
        next.and_then(|name| EXTENSIONS.iter().find(|extension| extension.0 == name))
    {
        known = true;
        enabled.insert(name);
        next = base;
    }
    known
}

/// Disable `name` and what builds on it.
fn disable(enabled: &mut BTreeSet<&'static str>, name: &str) {
    enabled.remove(name);
    for (dependent, _, base) in EXTENSIONS {
        if *base == Some(name) && enabled.contains(dependent) {
            disable(enabled, dependent);
        }
    }
}

fn extensions_of(cpu: &str) -> &'static [&'static str] {
    const V2: &[&str] = &["sse4.2", "popcnt"];
    const SANDY_BRIDGE: &[&str] = &["avx", "popcnt", "aes", "pclmul"];
    const V3: &[&str] = &["avx2", "fma", "f16c", "popcnt", "lzcnt", "bmi", "bmi2"];
    const HASWELL: &[&str] = &[
        "avx2", "fma", "f16c", "popcnt", "lzcnt", "bmi", "bmi2", "aes", "pclmul",
    ];
    match cpu {
        "core2" => &["ssse3"],
        "penryn" => &["sse4.1"],
        "x86-64-v2" | "nehalem" | "corei7" => V2,
        "westmere" => &["sse4.2", "popcnt", "aes", "pclmul"],
        "sandybridge" | "ivybridge" | "corei7-avx" | "core-avx-i" => SANDY_BRIDGE,
        "x86-64-v3" | "x86-64-v4" => V3,
        "native" | "haswell" | "core-avx2" | "broadwell" | "skylake" | "skylake-avx512"
        | "cascadelake" | "icelake-client" | "icelake-server" | "alderlake" | "sapphirerapids"
        | "znver1" | "znver2" | "znver3" | "znver4" | "znver5" => HASWELL,
        _ => &[],
    }
}

/// Whether the option only selects instructions for an x86 target.
pub fn is_x86_option(arg: &str) -> bool {
    let name = arg.strip_prefix("-mno-").or_else(|| arg.strip_prefix("-m"));
    arg.starts_with("-march=")
        || arg.starts_with("-mtune=")
        || name.is_some_and(|name| {
            name == "sse4"
                || name.starts_with("avx512")
                || EXTENSIONS.iter().any(|extension| extension.0 == name)
        })
}

pub fn x86_extensions(target: &Target, args: &[OsString]) -> BTreeSet<&'static str> {
    let mut enabled = BTreeSet::new();
    if target.arch != Arch::X86_64 {
        return enabled;
    }
    let args = || args.iter().filter_map(|arg| arg.to_str());
    // The oldest processor that runs a supported macOS has SSE4.1.
    let baseline = if target.os == TargetOs::MacOs {
        "sse4.1"
    } else {
        "sse2"
    };
    enable(&mut enabled, baseline);
    if let Some(cpu) = args()
        .filter_map(|arg| arg.strip_prefix("-march="))
        .next_back()
    {
        for name in extensions_of(cpu) {
            enable(&mut enabled, name);
        }
    }
    for arg in args() {
        match arg {
            "-msse4" => {
                enable(&mut enabled, "sse4.2");
            }
            "-mno-sse4" => disable(&mut enabled, "sse4.1"),
            "-mgeneral-regs-only" => enabled.clear(),
            _ => {
                if let Some(name) = arg.strip_prefix("-mno-") {
                    disable(&mut enabled, name);
                } else if let Some(name) = arg.strip_prefix("-m") {
                    enable(&mut enabled, name);
                }
            }
        }
    }
    enabled
}

/// Macros for the optional instructions of an ARM processor.
fn arm_extensions(target: &Target, args: &[OsString]) -> Vec<&'static str> {
    const ALL: [&str; 7] = [
        "__ARM_FEATURE_CRC32",
        "__ARM_FEATURE_AES",
        "__ARM_FEATURE_SHA2",
        "__ARM_FEATURE_CRYPTO",
        "__ARM_FEATURE_DOTPROD",
        "__ARM_FEATURE_SHA3",
        "__ARM_FEATURE_SHA512",
    ];
    let selected = args
        .iter()
        .filter_map(|arg| arg.to_str())
        .filter_map(|arg| {
            arg.strip_prefix("-march=")
                .or_else(|| arg.strip_prefix("-mcpu="))
        })
        .next_back();
    let Some(selected) = selected else {
        // Every ARM processor that runs macOS has all of them.
        return if target.os == TargetOs::MacOs {
            ALL.to_vec()
        } else {
            Vec::new()
        };
    };
    let mut parts = selected.split('+');
    let base = parts.next().unwrap_or_default();
    if base == "native" || base.starts_with("apple-") {
        return if target.os == TargetOs::MacOs {
            ALL.to_vec()
        } else {
            Vec::new()
        };
    }
    let minor = base
        .strip_prefix("armv8.")
        .and_then(|version| version.strip_suffix("-a"))
        .and_then(|version| version.parse::<u32>().ok())
        .unwrap_or(if base.starts_with("armv9") { 5 } else { 0 });
    let mut enabled = BTreeSet::new();
    if minor >= 1 {
        enabled.insert("__ARM_FEATURE_CRC32");
    }
    if minor >= 4 {
        enabled.insert("__ARM_FEATURE_DOTPROD");
    }
    for extension in parts {
        let names: &[&'static str] = match extension.trim_start_matches("no") {
            "crc" => &ALL[..1],
            "aes" => &ALL[1..2],
            "sha2" => &ALL[2..3],
            "crypto" => &ALL[1..4],
            "dotprod" => &ALL[4..5],
            "sha3" => &ALL[5..],
            _ => &[],
        };
        for name in names {
            if extension.starts_with("no") {
                enabled.remove(name);
            } else {
                enabled.insert(name);
            }
        }
    }
    enabled.into_iter().collect()
}

/// Macros for the enabled extensions, and the same for NEON.
pub fn feature_macros(target: &Target, args: &[OsString]) -> Vec<(&'static str, &'static str)> {
    let mut macros = Vec::new();
    if target.arch == Arch::AArch64 && !args.iter().any(|arg| arg == "-mgeneral-regs-only") {
        macros.extend([
            ("__ARM_NEON", "1"),
            ("__ARM_NEON__", "1"),
            ("__ARM_NEON_FP", "0xE"),
            ("__AARCH64_SIMD__", "1"),
        ]);
        macros.extend(
            arm_extensions(target, args)
                .into_iter()
                .map(|name| (name, "1")),
        );
    }
    let enabled = x86_extensions(target, args);
    for (name, macro_name, _) in EXTENSIONS {
        if enabled.contains(name) {
            macros.push((macro_name, "1"));
        }
    }
    if enabled.contains("sse") {
        macros.push(("__SSE_MATH__", "1"));
    }
    if enabled.contains("sse2") {
        macros.push(("__SSE2_MATH__", "1"));
    }
    macros
}
