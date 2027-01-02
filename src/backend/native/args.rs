//! Scalar argument allocation. Use the same register and stack cursor for
//! incoming parameters, outgoing frame sizing and actual call operands.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Abi {
    pub arch: Arch,
    pub regparm: u8,
    pub pic: bool,
    pub general_regs_only: bool,
}

pub(super) enum Location {
    Reg(usize, CType),
    Stack(i32),
    // RV64 permits the last named binary128 argument to straddle a7 and 0(sp).
    Split,
}

pub(super) struct Arguments {
    abi: Abi,
    int_limit: usize,
    gp: usize,
    pub fp: u8,
    pub bytes: usize,
}

impl Abi {
    pub fn scalar(self, ty: CType) -> Result<CType, String> {
        if ty.is_floating() {
            if self.general_regs_only && self.arch != Arch::Riscv64 {
                return Err(format!(
                    "unsupported native ELF scalar {ty:?} on {:?}",
                    self.arch
                ));
            }
        } else if ty.size() as usize > pointer_size() || ty == CType::Struct {
            return Err(format!("unsupported native ELF scalar {ty:?}"));
        }
        Ok(ty)
    }

    pub fn arguments(self, variadic: bool) -> Arguments {
        let int_limit = match self.arch {
            Arch::AArch64 | Arch::Riscv64 => 8,
            Arch::X86_64 => 6,
            Arch::Code16 | Arch::I386 if variadic => 0,
            Arch::Code16 | Arch::I386 => usize::from(self.regparm.min(3)),
        };
        Arguments {
            abi: self,
            int_limit,
            gp: 0,
            fp: 0,
            bytes: 0,
        }
    }
}

impl Arguments {
    // TACKY already splits AAPCS64 homogeneous aggregates into scalar
    // members, and small integer records into eightbytes. Only use the
    // scalar cursor when the *entire* group fits its register bank.
    pub fn check_group(
        &self,
        index: usize,
        groups: &[(usize, usize, Vec<bool>)],
        hfas: &[(usize, usize, CType, usize)],
    ) -> Result<(), String> {
        let Some((_, count, classes)) = groups.iter().find(|g| g.0 == index) else {
            return Ok(());
        };
        if self.abi.arch == Arch::AArch64 {
            if let Some(&(_, chunks, elem, members)) = hfas.iter().find(|g| g.0 == index) {
                if elem.is_floating()
                    && chunks == members
                    && members == *count
                    && usize::from(self.fp) + members <= 8
                {
                    return Ok(());
                }
            } else if !classes.contains(&true) && *count <= 2 && self.gp + count <= 8 {
                return Ok(());
            }
        }
        Err("unsupported native ELF aggregate argument layout".into())
    }

    pub fn place(&mut self, ty: CType, named: bool) -> Result<Location, String> {
        if ty.is_floating() {
            let has_fp_args = match self.abi.arch {
                Arch::AArch64 => true,
                Arch::X86_64 => ty != CType::LongDouble,
                Arch::Riscv64 => named && !self.abi.general_regs_only && ty != CType::LongDouble,
                _ => false,
            };
            if has_fp_args && self.fp < 8 {
                self.fp += 1;
                return Ok(Location::Reg(usize::from(self.fp - 1), ty));
            }
            if self.abi.arch == Arch::Riscv64 && self.gp < self.int_limit {
                // Unnamed and overflow FP arguments follow the integer ABI.
                // A variadic register pair must start at an even index.
                if ty != CType::LongDouble {
                    self.gp += 1;
                    let raw = if ty == CType::Float {
                        CType::Int
                    } else {
                        CType::Long
                    };
                    return Ok(Location::Reg(self.gp - 1, raw));
                }
                if !named {
                    self.gp = self.gp.next_multiple_of(2);
                }
                if self.gp + 2 <= self.int_limit {
                    self.gp += 2;
                    return Ok(Location::Reg(self.gp - 2, ty));
                }
                if self.gp < self.int_limit {
                    self.gp += 1;
                    self.bytes = 8;
                    return Ok(Location::Split);
                }
            }
        } else if self.gp < self.int_limit {
            self.gp += 1;
            return Ok(Location::Reg(self.gp - 1, ty));
        }

        let word = pointer_size();
        let offset = lower::align(self.bytes, ty.alignment().max(word))?;
        self.bytes = lower::align(offset + (ty.size() as usize).max(word), word)?;
        Ok(Location::Stack(offset as i32))
    }

    // AAPCS64 and SysV reserve an immutable va_list header after the two
    // register banks. TACKY copies that header on every va_start.
    pub fn va_size(&self) -> usize {
        match self.abi.arch {
            Arch::AArch64 => 64 + 128 + 32,
            Arch::X86_64 => 48 + 128 + 24,
            Arch::Code16 | Arch::I386 => 0,
            Arch::Riscv64 => 64,
        }
    }

    pub fn save_varargs(&self, ops: &mut Vec<Op<'_>>, base: i32, overflow: i32) -> i32 {
        use Register::{Arg, Stack, A};
        if self.abi.arch.is_ilp32() {
            return overflow;
        }
        let fp_base = base + 8 * self.int_limit as i32;
        let header = fp_base + 128;
        let first_fp = if self.abi.general_regs_only {
            8
        } else {
            self.fp
        };
        for i in self.gp..self.int_limit {
            ops.push(Op::Write(
                Arg(i),
                Stack,
                base + 8 * i as i32,
                CType::Pointer,
            ));
        }
        if self.abi.arch == Arch::Riscv64 {
            // The save area ends exactly where incoming stack arguments begin.
            return if self.gp == self.int_limit {
                overflow
            } else {
                base + 8 * self.gp as i32
            };
        }
        for i in first_fp..8 {
            ops.push(Op::Write(
                Arg(i as usize),
                Stack,
                fp_base + 16 * i32::from(i),
                CType::Vector128,
            ));
        }
        let (pointers, offsets) = if self.abi.arch == Arch::AArch64 {
            // AAPCS64 walks backwards from each bank's end using negative offsets.
            (
                vec![(0, overflow), (8, fp_base), (16, header)],
                [
                    (24, (self.gp as i64 - 8) * 8),
                    (28, (i64::from(first_fp) - 8) * 16),
                ],
            )
        } else {
            // SysV AMD64 counts forward from a common register save area.
            (
                vec![(8, overflow), (16, base)],
                [(0, self.gp as i64 * 8), (4, 48 + 16 * i64::from(first_fp))],
            )
        };
        for (d, addr) in pointers {
            ops.push(Op::StackAddress(A, addr));
            ops.push(Op::Write(A, Stack, header + d, CType::Pointer));
        }
        for (d, value) in offsets {
            ops.push(Op::Constant(A, value));
            ops.push(Op::Write(A, Stack, header + d, CType::Int));
        }
        header
    }
}
