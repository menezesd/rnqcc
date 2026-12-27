//! Clang's overloaded arm_neon.h intrinsics. The last constant gives the
//! element kind, unsigned flag (bit 4), and register width (bit 5).
//! Instruction operands here are addresses. Read sources before storing any
//! result so that overlapping input and output vectors work.

#[derive(Debug)]
pub(crate) struct Plan {
    pub template: String,
    /// A nonzero result is returned as a vector of bytes. A void operation
    /// writes through its first argument (the result of a multi-vector load,
    /// a transpose pair or a store).
    pub result_bytes: usize,
    /// Zero is a pointer. Other entries are vector byte counts.
    pub inputs: Vec<usize>,
    pub registers: usize,
}

fn arrangement(bytes: usize, element: usize) -> String {
    let suffix = match element {
        1 => 'b',
        2 => 'h',
        4 => 's',
        8 => 'd',
        _ => unreachable!(),
    };
    format!("{}{suffix}", bytes / element)
}

fn bank(bytes: usize) -> char {
    if bytes == 16 {
        'q'
    } else {
        'd'
    }
}

pub(crate) fn supports(op: &str) -> bool {
    has_immediate(op)
        || matches!(
            op,
            "vld1_v"
                | "vld1q_v"
                | "vld1_dup_v"
                | "vld1q_dup_v"
                | "vst1_v"
                | "vst1q_v"
                | "vld2_v"
                | "vld2q_v"
                | "vld3_v"
                | "vld3q_v"
                | "vld4_v"
                | "vld4q_v"
                | "vst2_v"
                | "vst2q_v"
                | "vst3_v"
                | "vst3q_v"
                | "vst4_v"
                | "vst4q_v"
                | "vtrn_v"
                | "vtrnq_v"
                | "vuzp_v"
                | "vuzpq_v"
                | "vzip_v"
                | "vzipq_v"
                | "vmovn_v"
                | "vmull_v"
        )
}

pub(crate) fn has_immediate(op: &str) -> bool {
    matches!(
        op,
        "vext_v"
            | "vextq_v"
            | "vshl_n_v"
            | "vshlq_n_v"
            | "vshr_n_v"
            | "vshrq_n_v"
            | "vsri_n_v"
            | "vsriq_n_v"
            | "vsli_n_v"
            | "vsliq_n_v"
            | "vshrn_n_v"
    )
}

pub(crate) fn select(op: &str, tag: i64, imm: i64) -> Result<Plan, String> {
    let bad = || format!("invalid type or immediate for __builtin_neon_{op}");
    if !(0..64).contains(&tag) {
        return Err(bad());
    }
    let elem = match tag & 15 {
        0 | 4 => 1,
        1 | 5 | 8 | 11 => 2,
        2 | 9 => 4,
        3 | 6 | 10 => 8,
        _ => return Err(bad()),
    };
    let bytes = if tag & 32 != 0 { 16 } else { 8 };
    let unsigned = tag & 16 != 0;
    let a = arrangement(bytes, elem);
    let r = bank(bytes);
    let bits = (elem * 8) as i64;
    let mut size = bytes;
    let mut inputs = vec![bytes];
    let mut registers = 1;
    let load = format!("ldr {r}16, %1");
    let store = format!("str {r}16, %0");
    let template = match op {
        "vld1_v" | "vld1q_v" => {
            inputs = vec![0];
            format!("{load}\n{store}")
        }
        "vld1_dup_v" | "vld1q_dup_v" => {
            inputs = vec![0];
            format!("ld1r {{ v16.{a} }}, %1\n{store}")
        }
        "vst1_v" | "vst1q_v" => {
            size = 0;
            inputs = vec![0, bytes];
            format!("{load}\n{store}")
        }
        "vld2_v" | "vld2q_v" | "vld3_v" | "vld3q_v" | "vld4_v" | "vld4q_v" | "vst2_v"
        | "vst2q_v" | "vst3_v" | "vst3q_v" | "vst4_v" | "vst4q_v" => {
            let count = (op.as_bytes()[3] - b'0') as usize;
            registers = count;
            size = 0;
            let regs = (16..16 + count)
                .map(|n| format!("v{n}.{a}"))
                .collect::<Vec<_>>()
                .join(", ");
            let full = (16..16 + count)
                .map(|n| format!("v{n}.{}b", bytes))
                .collect::<Vec<_>>()
                .join(", ");
            // 1D is not a valid multiple-structure arrangement. A list of
            // single-lane vectors already has interleaved memory order.
            let n = if bytes == elem { 1 } else { count };
            if op.starts_with("vld") {
                inputs = vec![0, 0];
                format!("ld{n} {{ {regs} }}, %1\nst1 {{ {full} }}, %0")
            } else {
                inputs = vec![0];
                let mut code = String::new();
                for i in 0..count {
                    inputs.push(bytes);
                    code.push_str(&format!("ldr {r}{}, %{}\n", 16 + i, 1 + i));
                }
                format!("{code}st{n} {{ {regs} }}, %0")
            }
        }
        "vtrn_v" | "vtrnq_v" | "vuzp_v" | "vuzpq_v" | "vzip_v" | "vzipq_v" if elem < bytes => {
            let ins = &op[1..4];
            size = 0;
            inputs = vec![0, bytes, bytes];
            registers = 4;
            format!("{load}\nldr {r}17, %2\n{ins}1 v18.{a}, v16.{a}, v17.{a}\n{ins}2 v19.{a}, v16.{a}, v17.{a}\nstp {r}18, {r}19, %0")
        }
        "vext_v" | "vextq_v" if (0..(bytes / elem) as i64).contains(&imm) => {
            registers = 2;
            inputs.push(bytes);
            format!(
                "{load}\nldr {r}17, %2\next v16.{bytes}b, v16.{bytes}b, v17.{bytes}b, #{}\n{store}",
                imm * elem as i64
            )
        }
        "vmovn_v" | "vshrn_n_v" if elem < 8 && bytes == 8 => {
            inputs = vec![16];
            let wide = arrangement(16, elem * 2);
            if op == "vmovn_v" {
                format!("ldr q16, %1\nxtn v16.{a}, v16.{wide}\n{store}")
            } else {
                if !(1..=bits).contains(&imm) {
                    return Err(bad());
                }
                format!("ldr q16, %1\nshrn v16.{a}, v16.{wide}, #{imm}\n{store}")
            }
        }
        "vmull_v" if elem > 1 && bytes == 16 => {
            inputs = vec![8, 8];
            registers = 2;
            let narrow = arrangement(8, elem / 2);
            let prefix = if tag & 15 == 5 {
                "p"
            } else if unsigned {
                "u"
            } else {
                "s"
            };
            format!("ldr d16, %1\nldr d17, %2\n{prefix}mull v16.{a}, v16.{narrow}, v17.{narrow}\n{store}")
        }
        "vshl_n_v" | "vshlq_n_v" | "vshr_n_v" | "vshrq_n_v" | "vsri_n_v" | "vsriq_n_v"
        | "vsli_n_v" | "vsliq_n_v" => {
            let ins = match &op[1..4] {
                "sri" => "sri",
                "sli" => "sli",
                "shl" => "shl",
                _ if unsigned => "ushr",
                _ => "sshr",
            };
            let left = matches!(ins, "sli" | "shl");
            if !(if left { 0..bits } else { 1..bits + 1 }).contains(&imm) {
                return Err(bad());
            }
            let (second, src) = if matches!(ins, "sri" | "sli") {
                inputs.push(bytes);
                registers = 2;
                (format!("ldr {r}17, %2\n"), 17)
            } else {
                (String::new(), 16)
            };
            let reg = |n| {
                if bytes == elem {
                    format!("d{n}")
                } else {
                    format!("v{n}.{a}")
                }
            };
            format!(
                "{load}\n{second}{ins} {}, {}, #{imm}\n{store}",
                reg(16),
                reg(src)
            )
        }
        _ if has_immediate(op) => return Err(bad()),
        _ => return Err(format!("unsupported NEON intrinsic __builtin_neon_{op}")),
    };
    Ok(Plan {
        template,
        result_bytes: size,
        inputs,
        registers,
    })
}
