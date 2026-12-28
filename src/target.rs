// ============================================================
// Target & Compiler Stage
// ============================================================

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    AArch64,
    I386,
    Code16,
    Riscv64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    MacOs,
    Linux,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub arch: Arch,
    pub os: TargetOs,
}

impl Arch {
    pub fn is_ilp32(self) -> bool {
        matches!(self, Self::I386 | Self::Code16)
    }

    pub fn uses_llvm(self) -> bool {
        self.is_ilp32() || self == Self::Riscv64
    }

    pub fn is_x86(self) -> bool {
        matches!(self, Self::X86_64 | Self::I386 | Self::Code16)
    }
}

// The front end has layout queries deep inside the AST and constant evaluator.
// Scope the data model to one translation unit. Nested invocations and parallel
// builds must never change each other's pointer widths or character types.
thread_local! {
    static LAYOUT_TARGET: std::cell::Cell<Target> = const { std::cell::Cell::new(Target::x86_64_linux()) };
    static UNSIGNED_CHAR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static MAX_VECTOR_ALIGNMENT: std::cell::Cell<usize> = const { std::cell::Cell::new(16) };
    /// Assembler names given by GNU `asm("name")` labels, keyed by C name.
    static ASM_LABELS: std::cell::RefCell<BTreeMap<String, String>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

/// Give a function or global variable the exact assembler name `label` in the
/// current translation unit. It gets no platform prefix.
pub(crate) fn set_asm_label(name: String, label: String) {
    ASM_LABELS.with_borrow_mut(|labels| labels.insert(name, label));
}

/// Moves the labels out, to handle one translation unit at a time.
pub(crate) fn take_asm_labels() -> BTreeMap<String, String> {
    ASM_LABELS.take()
}

pub(crate) fn asm_label(name: &str) -> Option<String> {
    ASM_LABELS.with_borrow(|labels| labels.get(name).cloned())
}

pub(crate) fn layout_target() -> Target {
    LAYOUT_TARGET.get()
}

pub(crate) fn pointer_size() -> usize {
    if layout_target().arch.is_ilp32() {
        4
    } else {
        8
    }
}

/// The largest alignment a vector type has by itself.
pub(crate) fn max_vector_alignment() -> usize {
    MAX_VECTOR_ALIGNMENT.get()
}

pub(crate) fn set_max_vector_alignment(alignment: usize) {
    MAX_VECTOR_ALIGNMENT.set(alignment);
}

impl Target {
    pub fn unsigned_char(self) -> bool {
        UNSIGNED_CHAR.get().unwrap_or_else(|| {
            matches!(self.arch, Arch::AArch64 | Arch::Riscv64) && self.os == TargetOs::Linux
        })
    }

    pub fn with_layout<T>(&self, f: impl FnOnce() -> T) -> T {
        self.with_char_layout(UNSIGNED_CHAR.get(), f)
    }

    pub(crate) fn with_char_layout<T>(
        &self,
        unsigned_char: Option<bool>,
        f: impl FnOnce() -> T,
    ) -> T {
        struct Restore(Target, Option<bool>, BTreeMap<String, String>, usize);
        impl Drop for Restore {
            fn drop(&mut self) {
                LAYOUT_TARGET.set(self.0);
                UNSIGNED_CHAR.set(self.1);
                ASM_LABELS.set(std::mem::take(&mut self.2));
                MAX_VECTOR_ALIGNMENT.set(self.3);
            }
        }
        let _restore = Restore(
            LAYOUT_TARGET.replace(*self),
            UNSIGNED_CHAR.replace(unsigned_char),
            ASM_LABELS.take(),
            MAX_VECTOR_ALIGNMENT.replace(
                if self.arch == Arch::AArch64 || self.os != TargetOs::Linux {
                    16
                } else {
                    usize::MAX
                },
            ),
        );
        f()
    }

    pub const SUPPORTED: [Self; 7] = [
        Self::x86_64_linux(),
        Self::x86_64_macos(),
        Self::aarch64_linux(),
        Self::aarch64_macos(),
        Self::i386_linux(),
        Self::code16_linux(),
        Self::riscv64_linux(),
    ];
    pub const ALIASES: [(&'static str, Self); 23] = [
        ("i386-linux", Self::i386_linux()),
        ("i686-linux", Self::i386_linux()),
        ("i386-unknown-linux-gnu", Self::i386_linux()),
        ("i686-linux-gnu", Self::i386_linux()),
        ("i386-16-linux", Self::code16_linux()),
        ("i386-unknown-linux-code16", Self::code16_linux()),
        ("riscv64-linux", Self::riscv64_linux()),
        ("riscv64-linux-gnu", Self::riscv64_linux()),
        ("riscv64-unknown-linux-gnu", Self::riscv64_linux()),
        ("linux", Self::x86_64_linux()),
        ("osx", Self::x86_64_macos()),
        ("macos", Self::x86_64_macos()),
        ("x86_64-linux", Self::x86_64_linux()),
        ("x86_64-unknown-linux-gnu", Self::x86_64_linux()),
        ("x86_64-osx", Self::x86_64_macos()),
        ("x86_64-macos", Self::x86_64_macos()),
        ("x86_64-apple-darwin", Self::x86_64_macos()),
        ("arm64-linux", Self::aarch64_linux()),
        ("aarch64-linux", Self::aarch64_linux()),
        ("aarch64-unknown-linux-gnu", Self::aarch64_linux()),
        ("arm64-macos", Self::aarch64_macos()),
        ("aarch64-macos", Self::aarch64_macos()),
        ("aarch64-apple-darwin", Self::aarch64_macos()),
    ];
    pub const fn i386_linux() -> Self {
        Self {
            arch: Arch::I386,
            os: TargetOs::Linux,
        }
    }
    pub const fn code16_linux() -> Self {
        Self {
            arch: Arch::Code16,
            os: TargetOs::Linux,
        }
    }
    pub const fn riscv64_linux() -> Self {
        Self {
            arch: Arch::Riscv64,
            os: TargetOs::Linux,
        }
    }

    pub const fn x86_64_linux() -> Self {
        Target {
            arch: Arch::X86_64,
            os: TargetOs::Linux,
        }
    }

    pub const fn x86_64_macos() -> Self {
        Target {
            arch: Arch::X86_64,
            os: TargetOs::MacOs,
        }
    }

    pub const fn aarch64_linux() -> Self {
        Target {
            arch: Arch::AArch64,
            os: TargetOs::Linux,
        }
    }

    pub const fn aarch64_macos() -> Self {
        Target {
            arch: Arch::AArch64,
            os: TargetOs::MacOs,
        }
    }

    pub fn show_symbol(&self, name: &str) -> String {
        if let Some(label) = asm_label(name) {
            return if label.chars().all(is_assembly_label_char) {
                label
            } else {
                format!("\"{label}\"")
            };
        }
        let name = mangle_assembly_label(name);
        match self.os {
            TargetOs::MacOs => format!("_{}", name),
            TargetOs::Linux => name,
        }
    }

    /// Spells a label that must not reach the object file's symbol table. The
    /// prefix is format-specific: Mach-O treats `.L` names as real symbols,
    /// which would let the linker split a function at its branch targets.
    pub fn local_label(&self, label: &str) -> String {
        match self.os {
            TargetOs::MacOs => format!("L{label}"),
            TargetOs::Linux => format!(".L{label}"),
        }
    }

    pub fn show_symbol_with_offset(&self, name: &str, offset: i64) -> String {
        let mut name = self.show_symbol(name);
        name.push_str(&assembly_offset_suffix(offset));
        name
    }

    pub fn show_data_label_expr(&self, name: &str) -> String {
        let Some(offset) = split_data_offset(name) else {
            return self.show_symbol(name);
        };
        self.show_symbol_with_offset(offset.base, offset.offset)
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALIASES
            .iter()
            .find_map(|(alias, target)| (*alias == name).then_some(*target))
    }

    pub fn triple_name(&self) -> &'static str {
        match (self.arch, self.os) {
            (Arch::I386, _) => "i386-linux",
            (Arch::Code16, _) => "i386-16-linux",
            (Arch::Riscv64, _) => "riscv64-linux",
            (Arch::X86_64, TargetOs::Linux) => "x86_64-linux",
            (Arch::X86_64, TargetOs::MacOs) => "x86_64-macos",
            (Arch::AArch64, TargetOs::Linux) => "aarch64-linux",
            (Arch::AArch64, TargetOs::MacOs) => "aarch64-macos",
        }
    }

    pub fn host() -> Self {
        match (std::env::consts::ARCH, std::env::consts::OS) {
            ("aarch64", "macos") => Self::aarch64_macos(),
            ("x86_64", "macos") => Self::x86_64_macos(),
            ("aarch64", _) => Self::aarch64_linux(),
            _ => Self::x86_64_linux(),
        }
    }

    pub fn cc_arch_args(&self) -> Vec<&'static str> {
        match (self.arch, self.os) {
            (Arch::X86_64, TargetOs::MacOs) => vec!["-arch", "x86_64"],
            (Arch::AArch64, TargetOs::MacOs) => vec!["-arch", "arm64"],
            _ => Vec::new(),
        }
    }

    pub fn can_use_host_driver(&self) -> bool {
        let host = Self::host();
        *self == host || (self.os == TargetOs::MacOs && host.os == TargetOs::MacOs)
    }

    pub fn long_double_size(&self) -> usize {
        match (self.arch, self.os) {
            (Arch::I386 | Arch::Code16, _) => 12,
            (Arch::AArch64, TargetOs::MacOs) => 8,
            _ => 16,
        }
    }
}

fn is_assembly_label_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '.')
}

pub struct DataOffset<'a> {
    pub base: &'a str,
    pub offset: i64,
}

pub fn split_data_offset(name: &str) -> Option<DataOffset<'_>> {
    let pos = name
        .char_indices()
        .rev()
        .find(|(idx, ch)| *idx > 0 && matches!(ch, '+' | '-'))?
        .0;
    let offset = name[pos..].parse().ok()?;
    Some(DataOffset {
        base: &name[..pos],
        offset,
    })
}

pub fn assembly_offset_suffix(offset: i64) -> String {
    if offset >= 0 {
        format!("+{offset}")
    } else {
        offset.to_string()
    }
}

pub fn is_valid_universal_character_value(value: u32) -> bool {
    validate_universal_character_value(value).is_ok()
}

pub fn validate_universal_character_value(value: u32) -> Result<(), &'static str> {
    if matches!(value, 0x24 | 0x40 | 0x60)
        || (0xA0..=0xD7FF).contains(&value)
        || (0xE000..=0x10FFFF).contains(&value)
    {
        Ok(())
    } else if value > 0x10FFFF || (0xD800..=0xDFFF).contains(&value) {
        Err("out-of-range universal character")
    } else {
        Err("basic character universal character")
    }
}

pub fn universal_character_error_message(context: &str, reason: &str) -> String {
    format!("invalid {context}: {reason}")
}

pub fn universal_character_escape_error(reason: &str) -> String {
    universal_character_error_message("universal character escape", reason)
}

pub fn universal_character_name_error(reason: &str) -> String {
    universal_character_error_message("universal character name", reason)
}

fn mangle_assembly_label(name: &str) -> String {
    if name.chars().all(is_assembly_label_char) && !name.starts_with("__rnqcc_u") {
        return name.to_string();
    }

    let mut hash = 0xcbf29ce484222325u64;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }

    let mut out = String::from("__rnqcc_u");
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if ch == '_' {
            out.push_str("__");
        } else {
            out.push_str("_x");
            out.push_str(&format!("{:x}", ch as u32));
            out.push('_');
        }
    }
    out.push_str("_h");
    out.push_str(&format!("{hash:016x}"));
    out
}
