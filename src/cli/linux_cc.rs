//! Direct Linux Makefile integration. Every named C translation unit goes
//! through rnqcc. Named sources can also use the internal CPP and integrated
//! assembler. Keep Clang for toolchain queries, flag probes and driver links.
use super::{compile_args, temp_path_for};
use rnqcc::tempfile::TempFile;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::Command;

fn checked(command: &mut Command) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|e| format!("running clang: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("clang failed ({status})"))
    }
}

// Kbuild chooses its compiler-specific headers using the identity it probed
// during configuration. Retain the same compatibility macros in the internal
// preprocessor. Other build systems use rnqcc's usual predefined macros.
fn kbuild_compatibility(cc: &mut Vec<OsString>, args: &[OsString]) {
    if !args.iter().any(|arg| arg == "-D__KERNEL__") {
        return;
    }
    let Ok(config) = std::fs::read_to_string("include/config/auto.conf") else {
        return;
    };
    let Some(v) = config
        .lines()
        .find_map(|s| s.strip_prefix("CONFIG_CLANG_VERSION=")?.parse::<u32>().ok())
        .filter(|v| *v != 0)
    else {
        return;
    };
    for (name, value) in [
        ("__clang__", 1),
        ("__clang_major__", v / 10000),
        ("__clang_minor__", v / 100 % 100),
        ("__clang_patchlevel__", v % 100),
    ] {
        cc.push(format!("-D{name}={value}").into());
    }
}

fn takes_cpp_operand(a: &str) -> bool {
    matches!(
        a,
        "-I" | "-D"
            | "-U"
            | "-include"
            | "-imacros"
            | "-isystem"
            | "-iquote"
            | "-idirafter"
            | "-MF"
            | "-MT"
            | "-MQ"
            | "-isysroot"
            | "--sysroot"
            | "-Xpreprocessor"
    )
}

// Keep the order of -D/-U, include paths and dependency requests, but do not
// forward version checks, frontend warnings or unrelated linker arguments.
fn cpp_options(cc: &mut Vec<OsString>, args: &[OsString]) {
    kbuild_compatibility(cc, args);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let s = a.to_string_lossy();
        if takes_cpp_operand(&s) {
            cc.push(a.clone());
            cc.extend(it.next().cloned());
        } else if matches!(
            s.as_ref(),
            "-x" | "-o" | "-target" | "--target" | "-Xassembler" | "-Xlinker"
        ) {
            it.next();
        } else if super::pic_flag(&s).is_some()
            || matches!(
                s.as_ref(),
                "-mgeneral-regs-only"
                    | "-mabi=lp64"
                    | "-mabi=lp64d"
                    | "-P"
                    | "-nostdinc"
                    | "-E"
                    | "-H"
                    | "-dM"
                    | "-dD"
                    | "-ansi"
                    | "-funsigned-char"
                    | "-fsigned-char"
                    | "-fno-unsigned-char"
                    | "-fno-signed-char"
                    | "-fshort-wchar"
                    | "-ffreestanding"
                    | "-fhosted"
                    | "-fgnu89-inline"
                    | "-fno-gnu89-inline"
            )
            || [
                "-D",
                "-U",
                "-I",
                "-isystem",
                "-idirafter",
                "-iquote",
                "-isysroot",
                "--sysroot=",
                "-include",
                "-imacros",
                "-Wp,",
                "-std=",
                "-M",
                "-O",
                "-fmacro-prefix-map=",
                "-ffile-prefix-map=",
            ]
            .iter()
            .any(|prefix| s.starts_with(prefix))
        {
            cc.push(a.clone());
        }
    }
}

fn asm_options(cc: &mut Vec<OsString>, args: &[OsString], target: &str) {
    cc.push("-fintegrated-as".into());
    for a in args {
        let s = a.to_string_lossy();
        if (target == "aarch64-linux" && (s.starts_with("-Wa,-march=") || s.starts_with("-march=")))
            || matches!(s.as_ref(), "-mabi=lp64" | "-mabi=lp64d")
        {
            cc.push(a.clone());
        }
    }
}

fn log_compilation(
    target: &str,
    src: &std::ffi::OsStr,
    out: &std::ffi::OsStr,
) -> Result<(), String> {
    if let Some(path) = std::env::var_os("RNQCC_LINUX_CC_LOG") {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let src = cwd.join(src);
        let dst = cwd.join(out);
        // One append per completed named source, including under parallel make.
        let record = format!("{target}\t{}\t{}\n", src.display(), dst.display());
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(record.as_bytes()))
            .map_err(|e| format!("writing compiler log {}: {e}", Path::new(&path).display()))?;
    }
    Ok(())
}

pub(super) fn run(args: Vec<OsString>, target: &str) -> Result<(), String> {
    let triple = match target {
        "aarch64-linux" => "aarch64-linux-gnu",
        "x86_64-linux" => "x86_64-linux-gnu",
        "riscv64-linux" => "riscv64-linux-gnu",
        _ => return Err(format!("unsupported RNQCC_LINUX_CC target {target}")),
    };
    let clang = || {
        let mut cmd = Command::new("clang");
        cmd.arg(format!("--target={triple}"));
        cmd
    };
    let internal_cpp = match std::env::var("RNQCC_LINUX_CPP").as_deref() {
        Ok("internal") => true,
        Ok("external") | Err(_) => args.iter().any(|a| a == "--internal-cpp"),
        Ok(v) => {
            return Err(format!(
                "RNQCC_LINUX_CPP must be internal or external, got {v}"
            ))
        }
    };
    let integrated = match std::env::var("RNQCC_LINUX_AS").as_deref() {
        Ok("integrated") => true,
        Ok("external") => false,
        Err(_) => args
            .iter()
            .rev()
            .find(|a| *a == "-fintegrated-as" || *a == "-fno-integrated-as")
            .is_some_and(|a| a == "-fintegrated-as"),
        Ok(v) => {
            return Err(format!(
                "RNQCC_LINUX_AS must be integrated or external, got {v}"
            ))
        }
    };
    let mut args = args;
    args.retain(|a| a != "--internal-cpp");
    let args = &args[1..];
    let has = |s: &str| args.iter().any(|a| a == s);
    let lang = args
        .windows(2)
        .rev()
        .find(|w| w[0] == "-x")
        .and_then(|w| w[1].to_str());
    let pp_only = has("-E") || has("-M") || has("-MM");
    let mut operand = false;
    let mut sources = args.iter().filter(|a| {
        if operand {
            operand = false;
            return false;
        }
        let s = a.to_string_lossy();
        operand = takes_cpp_operand(&s)
            || matches!(
                s.as_ref(),
                "-o" | "-x" | "-target" | "--target" | "-Xlinker" | "-Xassembler"
            );
        !s.starts_with('-')
            && Path::new(a).extension().is_some_and(|e| {
                e == "c" || e == "i" || e == "s" || e == "S" || (pp_only && e == "h")
            })
    });
    let Some(src) = sources.next() else {
        return checked(clang().args(args));
    };
    let ext = Path::new(src).extension().and_then(|x| x.to_str());
    let asm_cpp = lang == Some("assembler-with-cpp") || (lang.is_none() && ext == Some("S"));
    let assembly = asm_cpp || lang == Some("assembler") || (lang.is_none() && ext == Some("s"));
    if (pp_only && !internal_cpp) || (assembly && !integrated && !(asm_cpp && internal_cpp)) {
        return checked(clang().args(args));
    }
    let target = if target == "x86_64-linux" {
        match args
            .iter()
            .rev()
            .filter_map(|a| a.to_str())
            .find(|s| matches!(*s, "-m16" | "-m32" | "-m64"))
        {
            Some("-m16") => "i386-16-linux",
            Some("-m32") => "i386-linux",
            _ => target,
        }
    } else {
        target
    };
    let direct = integrated || matches!(target, "i386-linux" | "i386-16-linux" | "riscv64-linux");
    if sources.next().is_some() || !(has("-S") || has("-c") || pp_only) {
        return Err("Linux CC mode requires one source and -c, -S or -E".into());
    }
    let default_output = Path::new(Path::new(src).file_name().ok_or("missing input name")?)
        .with_extension(if has("-S") { "s" } else { "o" })
        .into_os_string();
    let out = args
        .windows(2)
        .find(|w| w[0] == "-o")
        .map_or(&default_output, |w| &w[1]);
    let source = src.to_string_lossy();
    let dst = args.windows(2).find(|w| w[0] == "-o").map(|w| &w[1]);
    if pp_only || (assembly && internal_cpp && integrated) || (assembly && !asm_cpp) {
        let mut cc = vec![
            "rnqcc".into(),
            "--target".into(),
            target.into(),
            "--internal-cpp".into(),
        ];
        cpp_options(&mut cc, args);
        if let Some(language) = lang {
            cc.extend(["-x".into(), language.into()]);
        }
        if let Some(out) = dst {
            cc.extend(["-o".into(), out.clone()]);
        }
        if !pp_only {
            asm_options(&mut cc, args, target);
            cc.push(if has("-S") { "-S" } else { "-c" }.into());
        }
        cc.push(src.clone());
        compile_args(cc).map_err(|e| format!("{source}: {e}"))?;
        return if pp_only {
            Ok(())
        } else {
            log_compilation(target, src, out)
        };
    }
    let pre = temp_path_for(&source, 0, "i")?;
    let _pre_guard = TempFile::new(&pre);
    let asm = temp_path_for(&source, 0, "s")?;
    let _asm_guard = TempFile::new(&asm);
    let _generated_pre;
    let input = if source.ends_with(".i") || (internal_cpp && !assembly) {
        src.clone()
    } else if internal_cpp {
        let mut cpp = vec![
            "rnqcc".into(),
            "--target".into(),
            target.into(),
            "--internal-cpp".into(),
            "-E".into(),
            "-P".into(),
            "-x".into(),
            "assembler-with-cpp".into(),
            src.clone(),
            "-o".into(),
            pre.clone().into(),
        ];
        cpp_options(&mut cpp, args);
        if !has("-MT") && !has("-MQ") {
            cpp.extend(["-MT".into(), out.clone()]);
        }
        let result = compile_args(cpp);
        _generated_pre = TempFile::new(&pre);
        result?;
        pre.into()
    } else {
        let mut cpp = clang();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            if arg == "-o" {
                it.next();
                continue;
            }
            if arg != "-S" && arg != "-c" {
                cpp.arg(arg);
            }
        }
        if !has("-MT")
            && !has("-MQ")
            && args
                .iter()
                .any(|a| a == "-MD" || a == "-MMD" || a.to_string_lossy().starts_with("-Wp,-M"))
        {
            cpp.arg("-MT").arg(out);
        }
        if assembly {
            cpp.arg("-P");
        }
        let result = checked(cpp.args(["-E", "-Wno-unused-command-line-argument", "-o", &pre]));
        // Writers can replace the reservation by atomic rename. Guard the
        // generated inode too, including on diagnostic exits.
        _generated_pre = TempFile::new(&pre);
        result?;
        pre.into()
    };
    if assembly {
        if has("-S") {
            return super::copy_output(&input.to_string_lossy(), &out.to_string_lossy());
        }
        if integrated {
            let mut cc = vec![
                "rnqcc".into(),
                "--target".into(),
                target.into(),
                "-c".into(),
                "-x".into(),
                "assembler".into(),
                input,
                "-o".into(),
                out.clone(),
            ];
            asm_options(&mut cc, args, target);
            compile_args(cc).map_err(|e| format!("{source}: {e}"))?;
        } else {
            checked(
                clang()
                    .args(["-x", "assembler", "-c"])
                    .arg(input)
                    .arg("-o")
                    .arg(out),
            )?;
        }
        return log_compilation(target, src, out);
    }
    let mut cc: Vec<OsString> = vec![
        "rnqcc".into(),
        "--target".into(),
        target.into(),
        if direct && has("-c") { "-c" } else { "-S" }.into(),
        input,
        "-o".into(),
        if direct || has("-S") {
            out.clone()
        } else {
            asm.clone().into()
        },
    ];
    if internal_cpp {
        cc.push("--internal-cpp".into());
        cpp_options(&mut cc, args);
    }
    if integrated && has("-c") {
        asm_options(&mut cc, args, target);
    }
    if !internal_cpp {
        if let Some(unsigned) = super::char_signedness(args) {
            cc.push(
                if unsigned {
                    "-funsigned-char"
                } else {
                    "-fsigned-char"
                }
                .into(),
            );
        }
    }
    if super::gnu89_inline_semantics(args) {
        cc.push("-fgnu89-inline".into());
    }
    // Kbuild appends a different code model for the vDSO and decompressor.
    // Preserve the last choice, otherwise absolute relocations break their links.
    if args
        .iter()
        .rev()
        .find(|a| a.to_string_lossy().starts_with("-mcmodel="))
        .is_some_and(|a| a == "-mcmodel=kernel")
    {
        cc.push("-mcmodel=kernel".into());
    }
    if let Some(flag) = args
        .iter()
        .rev()
        .find(|a| a.to_string_lossy().starts_with("-mregparm="))
    {
        cc.push(flag.clone());
    }
    if super::vectorization_flag(args) == Some(false) {
        cc.push("-fno-tree-vectorize".into());
    }
    if super::general_regs_only(args, target == "riscv64-linux") || has("-mno-sse") {
        cc.push("-mgeneral-regs-only".into());
    }
    if let Some(pic) = args
        .iter()
        .rev()
        .filter_map(|a| a.to_str())
        .find(|a| super::pic_flag(a).is_some())
    {
        cc.push(pic.into());
    }
    if direct {
        if let Some(jump) = args
            .iter()
            .rev()
            .filter_map(|a| a.to_str())
            .find(|s| matches!(*s, "-fjump-tables" | "-fno-jump-tables"))
        {
            cc.push(jump.into());
        }
    }
    if let Some(flag) = args
        .iter()
        .rev()
        .find(|a| a.to_string_lossy().starts_with("-g"))
    {
        cc.push(flag.clone());
    }
    if let Some(flag) = args
        .iter()
        .rev()
        .find(|a| a.to_string_lossy().starts_with("-fvisibility="))
    {
        cc.push(flag.clone());
    }
    for (on, off) in [
        ("-ffunction-sections", "-fno-function-sections"),
        ("-fdata-sections", "-fno-data-sections"),
    ] {
        if args
            .iter()
            .rev()
            .find(|a| *a == on || *a == off)
            .is_some_and(|a| a == on)
        {
            cc.push(on.into());
        }
    }
    for (on, off) in [
        ("-fomit-frame-pointer", "-fno-omit-frame-pointer"),
        ("-foptimize-sibling-calls", "-fno-optimize-sibling-calls"),
        ("-funwind-tables", "-fno-unwind-tables"),
        ("-fschedule-insns2", "-fno-schedule-insns2"),
        (
            "-fasynchronous-unwind-tables",
            "-fno-asynchronous-unwind-tables",
        ),
    ] {
        if let Some(flag) = args.iter().rev().find(|a| *a == on || *a == off) {
            cc.push(flag.clone());
        }
    }
    for flag in ["-ffreestanding", "-fshort-wchar"] {
        if has(flag) {
            cc.push(flag.into());
        }
    }
    if !internal_cpp
        && args
            .iter()
            .rev()
            .find(|a| a.to_string_lossy().starts_with("-O"))
            .is_some_and(|a| a != "-O0")
    {
        cc.push("--optimize".into());
    }
    let result = compile_args(cc);
    let _generated_asm = TempFile::new(&asm);
    result.map_err(|e| format!("{source}: {e}"))?;
    if !has("-S") && !direct {
        let mut assembler = clang();
        for a in args {
            if let Some(march) = a.to_string_lossy().strip_prefix("-Wa,-march=") {
                assembler.arg(format!("-march={march}"));
            }
        }
        checked(assembler.args(["-c", &asm, "-o"]).arg(out))?;
    }
    log_compilation(target, src, out)
}
