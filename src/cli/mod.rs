use clap::{Arg, ArgAction, Command};

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitStatus};
use std::sync::atomic::{AtomicUsize, Ordering};

use rnqcc::types::*;
use rnqcc::{compile, optimize};

pub fn current_target() -> rnqcc::target::Target {
    rnqcc::target::Target::host()
}

pub fn extension(filename: &str) -> &str {
    Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

pub fn input_kind(filename: &str, language: Option<&str>) -> Result<InputKind, String> {
    match language {
        Some("c" | "c-header") => return Ok(InputKind::CSource),
        Some("cpp-output") => return Ok(InputKind::PreprocessedC),
        Some("assembler" | "assembler-with-cpp") => return Ok(InputKind::Assembly),
        Some("none") | None => {}
        Some(language) => return Err(format!("unsupported language for -x: {}", language)),
    }
    if filename == "-" {
        // Standard input is C (GCC requires -x only when compiling it).
        return Ok(InputKind::CSource);
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    match ext {
        "c" | "h" => Ok(InputKind::CSource),
        "i" => Ok(InputKind::PreprocessedC),
        "s" | "S" => Ok(InputKind::Assembly),
        // `.lo` is a libtool object (LMDB's Makefile links them directly).
        "o" | "obj" | "lo" => Ok(InputKind::Object),
        "a" | "so" | "dylib" | "tbd" => Ok(InputKind::Library),
        // Versioned shared libraries: libfoo.so.1.2.3.
        _ if Path::new(filename)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(".so.")) =>
        {
            Ok(InputKind::Library)
        }
        _ => Err(format!(
            "expected C source, assembly, object, or library input with .c, .h, .i, .s, .S, .o, .obj, .a, .so, or .dylib extension: {}",
            filename
        )),
    }
}

pub fn validate_input(filename: &str, language: Option<&str>) -> Result<(), String> {
    input_kind(filename, language).map(|_| ())
}

pub fn is_compilable_c_input(kind: InputKind) -> bool {
    matches!(kind, InputKind::CSource | InputKind::PreprocessedC)
}

pub fn is_linker_input(kind: InputKind) -> bool {
    matches!(
        kind,
        InputKind::Assembly | InputKind::Object | InputKind::Library
    )
}

pub fn ensure_compilable_c_input(kind: InputKind, stage: &Stage) -> Result<(), String> {
    if !is_compilable_c_input(kind) {
        return Err(format!(
            "{} input cannot be used with {}",
            match kind {
                InputKind::Assembly => "assembly",
                InputKind::Object => "object",
                InputKind::Library => "library",
                InputKind::CSource | InputKind::PreprocessedC => "C",
            },
            match stage {
                Stage::Preprocess => "-E",
                Stage::Lex => "--stage lex",
                Stage::Parse => "--stage parse",
                Stage::Validate => "--stage validate",
                Stage::Tacky => "--stage tacky",
                Stage::Codegen => "--stage codegen",
                Stage::Assembly => "-S",
                Stage::Object => "-c",
                Stage::Executable => "linking",
            }
        ));
    }
    Ok(())
}

/// Default output for `-c`/`-S`/`-MD` without `-o`: like GCC and Clang, the
/// source's file name with a new extension, in the current directory.
pub fn default_output_name(src: &str, new_extension: &str) -> String {
    let name = Path::new(src)
        .file_name()
        .map(Path::new)
        .unwrap_or(Path::new(src));
    name.with_extension(new_extension)
        .to_string_lossy()
        .into_owned()
}

pub fn replace_extension(filename: &str, new_extension: &str) -> String {
    let path = Path::new(filename);
    path.with_extension(new_extension)
        .to_string_lossy()
        .into_owned()
}

pub fn same_existing_path(left: &str, right: &str) -> bool {
    if Path::new(left) == Path::new(right) {
        return true;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if let (Ok(left), Ok(right)) = (std::fs::metadata(left), std::fs::metadata(right)) {
            if left.is_file()
                && right.is_file()
                && left.dev() == right.dev()
                && left.ino() == right.ino()
            {
                return true;
            }
        }
    }

    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

pub fn move_or_copy_output(src: &str, dst: &str) -> Result<(), String> {
    if same_existing_path(src, dst) {
        return Ok(());
    }

    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            copy_output(src, dst).map_err(|copy_err| {
                format!(
                    "{}; also failed to rename from {}: {}",
                    copy_err, src, rename_err
                )
            })?;
            std::fs::remove_file(src)
                .map_err(|err| format!("could not remove temporary {}: {}", src, err))?;
            Ok(())
        }
    }
}

pub fn copy_output(src: &str, dst: &str) -> Result<(), String> {
    if same_existing_path(src, dst) {
        return Ok(());
    }
    if let Ok(metadata) = std::fs::symlink_metadata(dst) {
        // Preserve the traditional behavior for device files and symlinks:
        // copying to them writes through the destination instead of replacing
        // the directory entry with a regular file.
        if !metadata.file_type().is_file() {
            return std::fs::copy(src, dst)
                .map(|_| ())
                .map_err(|err| format!("could not write {}: {}", dst, err));
        }
    }

    let (temporary, file) = create_output_copy_temp(dst)?;
    drop(file);
    let temporary_path = temporary.to_string_lossy().into_owned();
    let temporary_guard = rnqcc::tempfile::TempFile::new(&temporary);
    let source_permissions = std::fs::metadata(src)
        .ok()
        .map(|metadata| metadata.permissions());
    let destination_permissions = std::fs::metadata(dst)
        .ok()
        .map(|metadata| metadata.permissions());

    if let Err(error) = std::fs::copy(src, &temporary) {
        return Err(format!("could not write {}: {}", dst, error));
    }
    if let Some(permissions) = destination_permissions.or(source_permissions) {
        if let Err(error) = std::fs::set_permissions(&temporary, permissions) {
            return Err(format!(
                "could not preserve permissions for {}: {}",
                dst, error
            ));
        }
    }
    match std::fs::rename(&temporary, dst) {
        Ok(()) => {}
        #[cfg(windows)]
        Err(rename_error) if Path::new(dst).exists() => {
            // Windows does not replace an existing directory entry with
            // rename. Remove it only after the complete copy has succeeded.
            std::fs::remove_file(dst).map_err(|remove_error| {
                format!(
                    "could not replace {} after staging {}: {}; initial rename failed: {}",
                    dst, temporary_path, remove_error, rename_error
                )
            })?;
            std::fs::rename(&temporary, dst).map_err(|error| {
                format!(
                    "could not publish {} from temporary {}: {}",
                    dst, temporary_path, error
                )
            })?;
        }
        Err(error) => {
            return Err(format!(
                "could not publish {} from temporary {}: {}",
                dst, temporary_path, error
            ));
        }
    }
    drop(temporary_guard);
    Ok(())
}

pub fn write_text_output(path: &str, contents: &str) -> Result<(), String> {
    write_output_bytes(path, contents.as_bytes())
}

fn write_output_bytes(path: &str, contents: &[u8]) -> Result<(), String> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if !metadata.file_type().is_file() {
            return std::fs::write(path, contents)
                .map_err(|err| format!("could not write {}: {}", path, err));
        }
    }

    let (temporary, file) = create_output_text_temp(path)?;
    drop(file);
    let temporary_path = temporary.to_string_lossy().into_owned();
    let temporary_guard = rnqcc::tempfile::TempFile::new(&temporary);
    if let Err(error) = std::fs::write(&temporary, contents) {
        return Err(format!("could not write {}: {}", path, error));
    }
    if let Ok(metadata) = std::fs::metadata(path) {
        if let Err(error) = std::fs::set_permissions(&temporary, metadata.permissions()) {
            return Err(format!(
                "could not preserve permissions for {}: {}",
                path, error
            ));
        }
    }
    match std::fs::rename(&temporary, path) {
        Ok(()) => {}
        #[cfg(windows)]
        Err(rename_error) if Path::new(path).exists() => {
            std::fs::remove_file(path).map_err(|remove_error| {
                format!(
                    "could not replace {} after staging {}: {}; initial rename failed: {}",
                    path, temporary_path, remove_error, rename_error
                )
            })?;
            std::fs::rename(&temporary, path).map_err(|error| {
                format!(
                    "could not publish {} from temporary {}: {}",
                    path, temporary_path, error
                )
            })?;
        }
        Err(error) => {
            return Err(format!(
                "could not publish {} from temporary {}: {}",
                path, temporary_path, error
            ));
        }
    }
    drop(temporary_guard);
    Ok(())
}

fn write_file_to_stdout(path: &str, append_newline: bool) -> Result<(), String> {
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("could not read {path}: {error}"))?;
    let mut stdout = std::io::stdout().lock();
    let mut buffer = [0u8; 64 * 1024];
    let mut last = None;
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| format!("could not read {path}: {error}"))?;
        if count == 0 {
            break;
        }
        stdout
            .write_all(&buffer[..count])
            .map_err(|error| format!("could not write output to stdout: {error}"))?;
        last = Some(buffer[count - 1]);
    }
    if append_newline && last != Some(b'\n') {
        stdout
            .write_all(b"\n")
            .map_err(|error| format!("could not write output to stdout: {error}"))?;
    }
    Ok(())
}

static OUTPUT_COPY_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn create_output_copy_temp(dst: &str) -> Result<(PathBuf, std::fs::File), String> {
    create_output_temp(dst, 0o600)
}

fn create_output_text_temp(dst: &str) -> Result<(PathBuf, std::fs::File), String> {
    create_output_temp(dst, 0o666)
}

fn create_output_temp(dst: &str, mode: u32) -> Result<(PathBuf, std::fs::File), String> {
    #[cfg(not(unix))]
    let _ = mode;
    let destination = Path::new(dst);
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let basename = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("output");
    let process_id = std::process::id();

    for _ in 0..100 {
        let counter = OUTPUT_COPY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{basename}.rnqcc-copy-{process_id}-{counter}"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "could not create temporary output beside {}: {}",
                    dst, error
                ));
            }
        }
    }

    Err(format!(
        "could not reserve a unique temporary output beside {}",
        dst
    ))
}

fn cleanup_generated_artifact(path: &str, generated: bool, keep_temps: bool) {
    if generated && !keep_temps {
        let _ = std::fs::remove_file(path);
    }
}

fn cleanup_generated_artifacts(artifacts: &[DriverArtifact], keep_temps: bool) {
    for artifact in artifacts {
        cleanup_generated_artifact(&artifact.path, artifact.generated, keep_temps);
    }
}

fn describe_exit_status(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit status {}", code),
        None => "terminated by signal".to_string(),
    }
}

pub fn run_command<I, S>(program: &str, args: I) -> Result<(), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    run_command_with_stdin(program, args, None)
}

fn run_command_with_stdin<I, S>(
    program: &str,
    args: I,
    stdin: Option<std::fs::File>,
) -> Result<(), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let args: Vec<OsString> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_os_string())
        .collect();
    let mut command = ProcessCommand::new(program);
    command.args(&args);
    if let Some(stdin) = stdin {
        command.stdin(std::process::Stdio::from(stdin));
    }
    let output = command
        .output()
        .map_err(|err| format!("failed to run {}: {}", program, err))?;
    if !output.status.success() {
        let rendered_args = args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut message = format!(
            "command failed ({}): {} {}",
            describe_exit_status(output.status),
            program,
            rendered_args
        );
        if !stderr.trim().is_empty() {
            message.push_str(&format!("\n{}", stderr.trim_end()));
        }
        if !stdout.trim().is_empty() {
            message.push_str(&format!("\n{}", stdout.trim_end()));
        }
        return Err(message);
    }
    if !output.stderr.is_empty() {
        std::io::stderr()
            .write_all(&output.stderr)
            .map_err(|err| format!("failed to write {} stderr: {}", program, err))?;
    }
    Ok(())
}

pub fn parse_response_file_args(contents: &str) -> Result<Vec<OsString>, String> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_arg = false;
    let mut quote = None;
    let mut chars = contents.chars();

    while let Some(ch) = chars.next() {
        if let Some(active_quote) = quote {
            match ch {
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    } else {
                        current.push('\\');
                    }
                    has_arg = true;
                }
                _ if ch == active_quote => quote = None,
                _ => {
                    current.push(ch);
                    has_arg = true;
                }
            }
            continue;
        }

        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                has_arg = true;
            }
            '\\' => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                } else {
                    current.push('\\');
                }
                has_arg = true;
            }
            _ if ch.is_whitespace() => {
                if has_arg {
                    args.push(OsString::from(std::mem::take(&mut current)));
                    has_arg = false;
                }
            }
            _ => {
                current.push(ch);
                has_arg = true;
            }
        }
    }

    if let Some(active_quote) = quote {
        return Err(format!(
            "unterminated {} quote in response file",
            active_quote
        ));
    }
    if has_arg {
        args.push(OsString::from(current));
    }
    Ok(args)
}

pub fn expand_response_args<I>(args: I) -> Result<Vec<OsString>, String>
where
    I: IntoIterator<Item = OsString>,
{
    fn expand_one(
        arg: OsString,
        depth: usize,
        base_dir: Option<&Path>,
        stack: &mut Vec<std::path::PathBuf>,
        out: &mut Vec<OsString>,
        literal_next: &mut bool,
    ) -> Result<(), String> {
        const MAX_RESPONSE_DEPTH: usize = 16;
        if std::mem::take(literal_next) {
            out.push(arg);
            return Ok(());
        }
        let Some(text) = arg.to_str() else {
            out.push(arg);
            return Ok(());
        };
        let Some(path) = text.strip_prefix('@') else {
            *literal_next = matches!(text, "-install_name" | "-Xlinker");
            out.push(arg);
            return Ok(());
        };
        if path.is_empty() {
            out.push(arg);
            return Ok(());
        }

        let response_path = Path::new(path);
        let resolved_path = if response_path.is_absolute() {
            response_path.to_path_buf()
        } else if let Some(base_dir) = base_dir {
            base_dir.join(response_path)
        } else {
            response_path.to_path_buf()
        };
        if depth > MAX_RESPONSE_DEPTH {
            return Err(format!(
                "response file nesting is too deep while reading {}",
                resolved_path.display()
            ));
        }
        let stack_path = std::fs::canonicalize(&resolved_path).map_err(|err| {
            format!(
                "could not read response file {}: {}",
                resolved_path.display(),
                err
            )
        })?;
        if stack.contains(&stack_path) {
            return Err(format!(
                "response file cycle while reading {}",
                resolved_path.display()
            ));
        }
        stack.push(stack_path);
        let result = (|| {
            let contents = std::fs::read_to_string(&resolved_path).map_err(|err| {
                format!(
                    "could not read response file {}: {}",
                    resolved_path.display(),
                    err
                )
            })?;
            let nested_base_dir = resolved_path.parent();
            for expanded in parse_response_file_args(&contents)
                .map_err(|err| format!("{}: {}", resolved_path.display(), err))?
            {
                expand_one(
                    expanded,
                    depth + 1,
                    nested_base_dir,
                    stack,
                    out,
                    literal_next,
                )?;
            }
            Ok(())
        })();
        stack.pop();
        result
    }

    let mut expanded = Vec::new();
    let mut stack = Vec::new();
    let mut literal_next = false;
    for arg in args {
        expand_one(arg, 0, None, &mut stack, &mut expanded, &mut literal_next)?;
    }
    Ok(expanded)
}

pub fn normalize_driver_arg_text(text: &str) -> Vec<OsString> {
    let mut normalized = Vec::new();
    match text {
        "-Wall" => normalized.push(OsString::from("--Wall")),
        "-Wuninitialized" | "-Wno-uninitialized" => normalized.push(OsString::from(format!("-{text}"))),
        "-Werror" => normalized.push(OsString::from("--Werror")),
        "-Wno-error" => normalized.push(OsString::from("--Wno-error")),
        "-Wcompare-distinct-pointer-types" => {
            normalized.push(OsString::from("--Wcompare-distinct-pointer-types"));
        }
        "-Wdeprecated-declarations" => {
            normalized.push(OsString::from("--Wdeprecated-declarations"));
        }
        "-Wno-unreachable" | "-Wno-unreachable-code" => {
            normalized.push(OsString::from("--Wno-unreachable"))
        }
        "-Wunreachable-code" | "-Wunreachable" => {
            normalized.push(OsString::from("--Wunreachable-code"))
        }
        "-Wno-missing-return" => normalized.push(OsString::from("--Wno-missing-return")),
        "-Wno-compare-distinct-pointer-types" => {
            normalized.push(OsString::from("--Wno-compare-distinct-pointer-types"));
        }
        "-Wno-deprecated-declarations" => {
            normalized.push(OsString::from("--Wno-deprecated-declarations"));
        }
        // Build systems use `-v` for compiler identification and diagnostics.
        // rnqcc does not currently expose a verbose-driver mode, but it must
        // accept the flag so compiler probes can proceed.
        "-Wextra" | "-Wpedantic" | "-pedantic" | "-pedantic-errors" | "-pipe" | "-v" | "-w" => {}
        "-O" | "-O1" | "-O2" | "-O3" | "-Os" | "-Oz" | "-Og" | "-Ofast" => {
            normalized.push(OsString::from("--optimize"));
        }
        "-O0" => {}
        _ if text.starts_with("-g") && !text.starts_with("-gcc") => {
            let enabled = !matches!(text, "-g0" | "-ggdb0");
            normalized.push(OsString::from(format!("--debug-info={enabled}")));
        }
        // `-usym` forces `sym` to be undefined for the linker (`-u sym` below).
        _ if text.starts_with("-u") && text.len() > 2 && !text.starts_with("-undef") => {
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(text));
        }
        "-ansi" | "-std" => {
            normalized.push(OsString::from("--Xpreprocessor"));
            normalized.push(OsString::from(text));
        }
        "-pthread" => {
            normalized.push(OsString::from("--Xpreprocessor"));
            normalized.push(OsString::from(text));
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(text));
        }
        "-shared" | "-static" | "-rdynamic" | "-dynamiclib" | "-pie" | "-no-pie"
        // Darwin linker-driver flags (Tcl's, CPython's, and libtool's links).
        | "-headerpad_max_install_names" | "-bundle" | "-dynamic" | "-flat_namespace"
        | "-twolevel_namespace" | "-dead_strip" | "-single_module" | "-search_paths_first"
        | "-prebind" => {
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(text));
        }
        "-fsyntax-only" => {
            normalized.push(OsString::from("--stage"));
            normalized.push(OsString::from("validate"));
        }
        "-L" | "-l" | "-F" | "-framework" | "-Xlinker" => {
            normalized.push(OsString::from("--linker-arg"));
        }
        "-Xassembler" => normalized.push(OsString::from("--assembler-arg")),
        "-MM" => normalized.push(OsString::from("--MM")),
        "-MD" => normalized.push(OsString::from("--MD")),
        "-MG" => normalized.push(OsString::from("--MG")),
        "-MMD" => normalized.push(OsString::from("--MMD")),
        "-MF" => normalized.push(OsString::from("--MF")),
        "-MP" => normalized.push(OsString::from("--MP")),
        "-MT" => normalized.push(OsString::from("--MT")),
        "-MQ" => normalized.push(OsString::from("--MQ")),
        "-dD" => normalized.push(OsString::from("--dump-macro-definitions")),
        "-dM" => normalized.push(OsString::from("--dump-macros")),
        "-H" => normalized.push(OsString::from("--trace-includes")),
        "-P" => normalized.push(OsString::from("--suppress-line-markers")),
        "-nostdinc" => normalized.push(OsString::from("--nostdinc")),
        "-nostdlib" => normalized.push(OsString::from("--nostdlib")),
        "-nodefaultlibs" => normalized.push(OsString::from("--nodefaultlibs")),
        "-isysroot" => normalized.push(OsString::from("--isysroot")),
        "-Xpreprocessor" => normalized.push(OsString::from("--Xpreprocessor")),
        "-imacros" => normalized.push(OsString::from("--imacros")),
        "-include" => normalized.push(OsString::from("--include")),
        "-iquote" => normalized.push(OsString::from("--iquote")),
        "-isystem" => normalized.push(OsString::from("--isystem")),
        "-idirafter" => normalized.push(OsString::from("--idirafter")),
        _ if text.starts_with("-Wl,") => {
            for part in text["-Wl,".len()..]
                .split(',')
                .filter(|part| !part.is_empty())
            {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(format!("-Wl,{part}")));
            }
        }
        _ if text.starts_with("-Xlinker=") => {
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(format!(
                "-Wl,{}",
                &text["-Xlinker=".len()..]
            )));
        }
        _ if text.starts_with("-Xassembler=") => {
            normalized.push(OsString::from("--assembler-arg"));
            normalized.push(OsString::from(&text["-Xassembler=".len()..]));
        }
        // `-Wp,a,b` hands options to the preprocessor (`-Wp,-dM`,
        // `-Wp,-MD,deps.d`); map the ones rnqcc models onto its own flags.
        _ if text.starts_with("-Wp,") => {
            let parts: Vec<&str> = text["-Wp,".len()..]
                .split(',')
                .filter(|part| !part.is_empty())
                .collect();
            let mut index = 0;
            while index < parts.len() {
                let part = parts[index];
                match part {
                    "-dM" => normalized.push(OsString::from("--dump-macros")),
                    "-dD" => normalized.push(OsString::from("--dump-macro-definitions")),
                    "-P" => normalized.push(OsString::from("--suppress-line-markers")),
                    "-MD" | "-MMD" if index + 1 < parts.len() => {
                        normalized.push(OsString::from(if part == "-MD" {
                            "--MD"
                        } else {
                            "--MMD"
                        }));
                        normalized.push(OsString::from("--MF"));
                        normalized.push(OsString::from(parts[index + 1]));
                        index += 1;
                    }
                    "-MF" | "-MT" | "-MQ" | "-D" | "-U" | "-I" | "-isystem" | "-iquote"
                    | "-imacros" | "-include" if index + 1 < parts.len() => {
                        normalized.extend(normalize_driver_arg_text(part));
                        normalized.push(OsString::from(parts[index+1]));
                        index += 1;
                    }
                    "-MP" | "-MG" | "-M" | "-MM" | "-nostdinc" | "-H" => {
                        normalized.extend(normalize_driver_arg_text(part));
                    }
                    _ if part.starts_with("-D")
                        || part.starts_with("-U")
                        || part.starts_with("-I") =>
                    {
                        normalized.extend(normalize_driver_arg_text(part));
                    }
                    _ => {
                        normalized.push(OsString::from("--Xpreprocessor"));
                        normalized.push(OsString::from(part));
                    }
                }
                index += 1;
            }
        }
        _ if text.starts_with("-Wa,") => {
            for part in text["-Wa,".len()..]
                .split(',')
                .filter(|part| !part.is_empty())
            {
                normalized.push(OsString::from("--assembler-arg"));
                normalized.push(OsString::from(part));
            }
        }
        _ if text.starts_with("-W") => {}
        _ if text.starts_with("-isysroot") && text.len() > "-isysroot".len() => {
            normalized.push(OsString::from("--isysroot"));
            normalized.push(OsString::from(&text["-isysroot".len()..]));
        }
        _ if text.starts_with("--sysroot=") => {
            normalized.push(OsString::from("--sysroot"));
            normalized.push(OsString::from(&text["--sysroot=".len()..]));
        }
        _ if text.starts_with("-std=") => {
            normalized.push(OsString::from("--Xpreprocessor"));
            normalized.push(OsString::from(text));
            // C23 spells bool/true/false/nullptr/alignas/alignof as keywords and
            // <stdbool.h> no longer defines them; map them onto the forms the
            // parser understands.
            if matches!(
                &text["-std=".len()..],
                "c2x" | "c23" | "gnu2x" | "gnu23" | "c2y" | "gnu2y" | "iso9899:2024"
            ) {
                for define in [
                    "bool=_Bool",
                    "true=1",
                    "false=0",
                    "nullptr=((void*)0)",
                    "alignas=_Alignas",
                    "alignof=_Alignof",
                ] {
                    normalized.push(OsString::from("-D"));
                    normalized.push(OsString::from(define));
                }
            }
        }
        "-fPIC" | "-fpic" | "-fPIE" | "-fpie" => {
            normalized.push(OsString::from("--Xpreprocessor"));
            normalized.push(OsString::from(text));
            normalized.push(OsString::from("--assembler-arg"));
            normalized.push(OsString::from(text));
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(text));
        }
        "-finstrument-functions" => {
            normalized.push(OsString::from("--finstrument-functions"));
        }
        "-fpermissive" => {
            normalized.push(OsString::from("--fpermissive"));
        }
        _ if text.starts_with("-fsanitize=")
            || text.starts_with("-fuse-ld=")
            || text.starts_with("-static-lib")
            || text.starts_with("-shared-lib") =>
        {
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(text));
        }
        _ if text == "-flto" || text.starts_with("-flto=") => {
            normalized.push(OsString::from("--lto"));
        }
        "-fno-lto" => normalized.push(OsString::from("--no-lto")),
        // These switches only affect object contents; the host preprocessor
        // may reject GCC-only spellings.
        _ if text.starts_with("-flto")
            || text == "-ffat-lto-objects"
            || text == "-fno-fat-lto-objects"
            || text == "-fuse-linker-plugin"
            || text.starts_with("-fprofile-")
            || text == "-fprofile-arcs"
            || text == "-ftest-coverage" => {}
        _ if text.starts_with("-f") || text.starts_with("-m") => {
            normalized.push(OsString::from("--Xpreprocessor"));
            normalized.push(OsString::from(text));
        }
        _ if text.starts_with("-F") && text.len() > "-F".len() => {
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(text));
        }
        _ if text.starts_with("-L") && text.len() > "-L".len() => {
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(text));
        }
        _ if text.starts_with("-l") && text.len() > "-l".len() => {
            normalized.push(OsString::from("--linker-arg"));
            normalized.push(OsString::from(text));
        }
        _ if text.starts_with("-MF") && text.len() > "-MF".len() => {
            normalized.push(OsString::from("--MF"));
            normalized.push(OsString::from(&text["-MF".len()..]));
        }
        _ if text.starts_with("-MT") && text.len() > "-MT".len() => {
            normalized.push(OsString::from("--MT"));
            normalized.push(OsString::from(&text["-MT".len()..]));
        }
        _ if text.starts_with("-MQ") && text.len() > "-MQ".len() => {
            normalized.push(OsString::from("--MQ"));
            normalized.push(OsString::from(&text["-MQ".len()..]));
        }
        _ if text.starts_with("-imacros") && text.len() > "-imacros".len() => {
            normalized.push(OsString::from("--imacros"));
            normalized.push(OsString::from(&text["-imacros".len()..]));
        }
        _ if text.starts_with("-include") && text.len() > "-include".len() => {
            normalized.push(OsString::from("--include"));
            normalized.push(OsString::from(&text["-include".len()..]));
        }
        _ if text.starts_with("-iquote") && text.len() > "-iquote".len() => {
            normalized.push(OsString::from("--iquote"));
            normalized.push(OsString::from(&text["-iquote".len()..]));
        }
        _ if text.starts_with("-isystem") && text.len() > "-isystem".len() => {
            normalized.push(OsString::from("--isystem"));
            normalized.push(OsString::from(&text["-isystem".len()..]));
        }
        _ if text.starts_with("-idirafter") && text.len() > "-idirafter".len() => {
            normalized.push(OsString::from("--idirafter"));
            normalized.push(OsString::from(&text["-idirafter".len()..]));
        }
        _ if text.starts_with("-I") && text.len() > "-I".len() => {
            normalized.push(OsString::from("-I"));
            normalized.push(OsString::from(&text["-I".len()..]));
        }
        _ if text.starts_with("-D") && text.len() > "-D".len() => {
            normalized.push(OsString::from("-D"));
            normalized.push(OsString::from(&text["-D".len()..]));
        }
        _ if text.starts_with("-U") && text.len() > "-U".len() => {
            normalized.push(OsString::from("-U"));
            normalized.push(OsString::from(&text["-U".len()..]));
        }
        _ => normalized.push(OsString::from(text)),
    }
    normalized
}

/// Whether the last normalized argument is an option still waiting for its
/// separate value.
fn previous_option_takes_value(normalized: &[OsString]) -> bool {
    normalized
        .last()
        .and_then(|arg| arg.to_str())
        .is_some_and(|arg| {
            matches!(
                arg,
                "-o" | "-I"
                    | "-D"
                    | "-U"
                    | "-x"
                    | "-t"
                    | "--target"
                    | "--cc"
                    | "--sysroot"
                    | "--isysroot"
                    | "--MF"
                    | "--MT"
                    | "--MQ"
                    | "--linker-arg"
                    | "--assembler-arg"
                    | "--Xpreprocessor"
                    | "--lto-origin"
                    | "--include"
                    | "--imacros"
                    | "--iquote"
                    | "--isystem"
                    | "--idirafter"
            )
        })
}

pub fn normalize_driver_args<I>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = OsString>,
{
    fn normalize_separate_arg(flag: &str, value: &str) -> Option<Vec<OsString>> {
        let mut normalized = Vec::new();
        match flag {
            "-std" => {
                normalized.push(OsString::from("--Xpreprocessor"));
                normalized.push(OsString::from(format!("-std={value}")));
            }
            "-isysroot" => {
                normalized.push(OsString::from("--isysroot"));
                normalized.push(OsString::from(value));
            }
            "-Xpreprocessor" => {
                normalized.push(OsString::from("--Xpreprocessor"));
                normalized.push(OsString::from(value));
            }
            "-Xlinker" => {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(format!("-Wl,{value}")));
            }
            "-Xassembler" => {
                normalized.push(OsString::from("--assembler-arg"));
                normalized.push(OsString::from(value));
            }
            "-imacros" => {
                normalized.push(OsString::from("--imacros"));
                normalized.push(OsString::from(value));
            }
            "-include" => {
                normalized.push(OsString::from("--include"));
                normalized.push(OsString::from(value));
            }
            "-iquote" => {
                normalized.push(OsString::from("--iquote"));
                normalized.push(OsString::from(value));
            }
            "-isystem" => {
                normalized.push(OsString::from("--isystem"));
                normalized.push(OsString::from(value));
            }
            "-idirafter" => {
                normalized.push(OsString::from("--idirafter"));
                normalized.push(OsString::from(value));
            }
            "-MF" => {
                normalized.push(OsString::from("--MF"));
                normalized.push(OsString::from(value));
            }
            "-MT" => {
                normalized.push(OsString::from("--MT"));
                normalized.push(OsString::from(value));
            }
            "-MQ" => {
                normalized.push(OsString::from("--MQ"));
                normalized.push(OsString::from(value));
            }
            "-I" | "-D" | "-U" => {
                normalized.push(OsString::from(flag));
                normalized.push(OsString::from(value));
            }
            "-u" => {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(format!("-u{value}")));
            }
            "-L" => {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(format!("-L{value}")));
            }
            "-l" => {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(format!("-l{value}")));
            }
            "-F" => {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(format!("-F{value}")));
            }
            "-framework" => {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from("-framework"));
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(value));
            }
            "-install_name"
            | "-compatibility_version"
            | "-current_version"
            | "-undefined"
            | "-bundle_loader"
            | "-headerpad"
            | "-multiply_defined"
            | "-exported_symbols_list"
            | "-unexported_symbols_list" => {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(flag));
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from(value));
            }
            // Darwin's `-arch` selects the target; rnqcc adds the matching
            // `-arch` to every host-driver command itself (a second copy makes
            // Clang refuse `-E` with "multiple -arch options").
            "-arch" => {
                let target = match value {
                    "arm64" | "arm64e" | "aarch64" => "aarch64-macos",
                    "x86_64" | "x86_64h" => "x86_64-macos",
                    _ => return None,
                };
                normalized.push(OsString::from("--target"));
                normalized.push(OsString::from(target));
            }
            _ => return None,
        }
        Some(normalized)
    }

    let args: Vec<OsString> = args.into_iter().collect();
    let mut normalized = Vec::new();
    let mut index = 0;
    let mut optimize_index = None;
    while index < args.len() {
        // Darwin `-sectcreate <segment> <section> <file>` takes three values
        // (Tcl embeds its Info.plist this way).
        if args[index].to_str() == Some("-sectcreate") {
            if let Some(values) = args.get(index + 1..index + 4) {
                normalized.push(OsString::from("--linker-arg"));
                normalized.push(OsString::from("-sectcreate"));
                for value in values {
                    normalized.push(OsString::from("--linker-arg"));
                    normalized.push(value.clone());
                }
                index += 4;
                continue;
            }
        }
        if let (Some(flag), Some(value)) = (
            args[index].to_str(),
            args.get(index + 1).and_then(|arg| arg.to_str()),
        ) {
            if let Some(pair) = normalize_separate_arg(flag, value) {
                normalized.extend(pair);
                index += 2;
                continue;
            }
        }

        let arg = args[index].clone();
        let Some(text) = arg.to_str() else {
            normalized.push(arg);
            index += 1;
            continue;
        };

        if text == "--" {
            normalized.extend_from_slice(&args[index..]);
            break;
        }

        // Makefiles expand unset variables inside quotes (`"$(EXTRA)"`); GCC
        // and Clang ignore such an empty argument unless an option takes it
        // as its value.
        if text.is_empty() && !previous_option_takes_value(&normalized) {
            index += 1;
            continue;
        }

        // Compiler drivers permit repeated optimization levels; the last
        // one controls the build, including -O0 disabling a previous -O2.
        if matches!(
            text,
            "--optimize" | "-O" | "-O0" | "-O1" | "-O2" | "-O3" | "-Os" | "-Oz" | "-Og" | "-Ofast"
        ) {
            if let Some(previous) = optimize_index.take() {
                normalized.remove(previous);
            }
            if text != "-O0" {
                optimize_index = Some(normalized.len());
                normalized.push(OsString::from("--optimize"));
            }
            normalized.push(OsString::from("--Xpreprocessor"));
            normalized.push(OsString::from(if text == "--optimize" {
                "-O2"
            } else {
                text
            }));
            index += 1;
            continue;
        }

        let normalized_arg = normalize_driver_arg_text(text);
        if normalized_arg.len() == 1 && normalized_arg[0] == arg {
            normalized.push(arg);
        } else {
            normalized.extend(normalized_arg);
        }
        index += 1;
    }
    normalized
}

pub fn temp_path_for(src: &str, index: usize, extension: &str) -> Result<String, String> {
    static TEMP_PATH_COUNTER: AtomicUsize = AtomicUsize::new(0);
    let stem = Path::new(src)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("input");
    let directory = std::env::temp_dir();
    for _ in 0..100 {
        let counter = TEMP_PATH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = directory.join(format!(
            "rnqcc-{}-{}-{}-{}.{}",
            std::process::id(),
            index,
            stem,
            counter,
            extension
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => {
                drop(file);
                return Ok(candidate.to_string_lossy().into_owned());
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "could not reserve temporary path {}: {}",
                    candidate.to_string_lossy(),
                    error
                ));
            }
        }
    }

    Err(format!(
        "could not reserve a unique temporary path in {}",
        directory.to_string_lossy()
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    CSource,
    PreprocessedC,
    Assembly,
    Object,
    Library,
}

mod cpu_features;
mod lto;
mod preprocess_driver;
pub use preprocess_driver::*;

pub struct CompileInvocation<'a> {
    stage: &'a Stage,
    preprocessed_src: &'a str,
    origin: &'a str,
    target: &'a Target,
    opt_flags: &'a optimize::OptimizationFlags,
    no_coalescing: bool,
    instrument_functions: bool,
    permissive: bool,
    gnu_inline_mode: bool,
    no_builtin: bool,
    freestanding: bool,
    general_regs_only: bool,
    kernel_code_model: bool,
    regparm: u8,
    integrated_as: bool,
    assembler_arch: Option<&'a str>,
    visibility: ElfVisibility,
    function_sections: bool,
    data_sections: bool,
    native_elf: bool,
    pic: bool,
    no_jump_tables: bool,
    no_unwind_tables: bool,
    vectorizer: optimize::vectorize::Options,
    no_sibling_calls: bool,
    frame_pointer: bool,
    avx: bool,
    no_vector_registers: bool,
    short_wchar: bool,
    unsigned_char: Option<bool>,
    keep_temps: bool,
    cleanup_preprocessed: bool,
    dumps: compile::DumpOptions,
    warnings: compile::WarningOptions,
    /// More sources to compile as one with the first, and their origins.
    joined: &'a [(String, String)],
    whole_program: bool,
    /// Receives the preprocessed source.
    source_text: Option<&'a mut String>,
}

/// Applies the packing pragmas that are left in a preprocessed file. If the
/// file may not be changed, returns the path of a changed copy.
fn apply_pragma_pack(
    path: &str,
    in_place: bool,
    source_text: Option<&mut String>,
) -> Result<Option<String>, String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(None);
    };
    let packed = apply_pragma_pack_to_preprocessed_text(&text)?;
    let changed = packed != text;
    if let Some(source_text) = source_text {
        *source_text = text;
    }
    if !changed {
        return Ok(None);
    }
    let copy = (!in_place)
        .then(|| temp_path_for(path, 0, "i"))
        .transpose()?;
    let target = copy.as_deref().unwrap_or(path);
    std::fs::write(target, packed).map_err(|err| format!("could not rewrite {target}: {err}"))?;
    Ok(copy)
}

pub fn do_compile(invocation: CompileInvocation<'_>) -> Result<String, String> {
    // External preprocessors leave `#pragma pack` in their output. Generated
    // temp files are rewritten in place; a user-supplied `.i` is rewritten
    // into a temporary copy so the input file is left untouched.
    let copy = apply_pragma_pack(
        invocation.preprocessed_src,
        invocation.cleanup_preprocessed,
        invocation.source_text,
    )?;
    let packed_copy = copy.is_some();
    let source = copy.unwrap_or_else(|| invocation.preprocessed_src.to_string());
    for (path, _) in invocation.joined {
        apply_pragma_pack(path, true, None)?;
    }
    let invocation = CompileInvocation {
        preprocessed_src: &source,
        cleanup_preprocessed: invocation.cleanup_preprocessed || packed_copy,
        source_text: None,
        ..invocation
    };
    let mut sources = vec![(source.clone(), invocation.origin.to_string())];
    sources.extend_from_slice(invocation.joined);
    let object = (*invocation.stage == Stage::Object && invocation.integrated_as)
        .then(|| temp_path_for(&source, 0, "o"))
        .transpose()?;
    let compile_outcome = compile::compile_sources(
        invocation.stage,
        &sources,
        invocation.whole_program,
        compile::CompileOptions {
            target: invocation.target,
            opt_flags: invocation.opt_flags,
            no_coalescing: invocation.no_coalescing,
            instrument_functions: invocation.instrument_functions,
            compatibility: compile::CompatibilityOptions {
                permissive: invocation.permissive,
                gnu_inline_mode: invocation.gnu_inline_mode,
                no_builtin: invocation.no_builtin,
                freestanding: invocation.freestanding,
                general_regs_only: invocation.general_regs_only,
                kernel_code_model: invocation.kernel_code_model,
                short_wchar: invocation.short_wchar,
                unsigned_char: invocation.unsigned_char,
                regparm: invocation.regparm,
                pic: invocation.pic,
                native_elf: invocation.native_elf,
                visibility: invocation.visibility,
                function_sections: invocation.function_sections,
                data_sections: invocation.data_sections,
                no_jump_tables: invocation.no_jump_tables,
                no_unwind_tables: invocation.no_unwind_tables,
                vectorizer: invocation.vectorizer,
                no_sibling_calls: invocation.no_sibling_calls,
                frame_pointer: invocation.frame_pointer,
                avx: invocation.avx,
                no_vector_registers: invocation.no_vector_registers,
            },
            dumps: invocation.dumps,
            warnings: invocation.warnings,
        },
        object.as_deref(),
        invocation.assembler_arch,
    );
    if invocation.cleanup_preprocessed && !invocation.keep_temps {
        let _ = std::fs::remove_file(invocation.preprocessed_src);
    }
    if let Some(object) = object {
        if let Err(err) = compile_outcome {
            cleanup_generated_artifact(&object, true, false);
            return Err(err);
        }
        return Ok(object);
    }
    compile_outcome?;
    Ok(replace_extension(invocation.preprocessed_src, "s"))
}

pub fn gcc_arch_args(target: &Target) -> Vec<&'static str> {
    target.cc_arch_args()
}

pub fn external_cpp_target_macro_args(target: &Target, flags: &[OsString]) -> Vec<OsString> {
    let mut args = Vec::new();
    for name in [
        "__x86_64__",
        "__amd64__",
        "__aarch64__",
        "__arm64__",
        "__linux__",
        "__linux",
        "linux",
        "__ELF__",
        "__APPLE__",
        "__MACH__",
        "__APPLE_CC__",
        "__APPLE_CPP__",
        "__LDBL_MAX__",
    ] {
        args.push(OsString::from(format!("-U{name}")));
    }
    // Libraries use the intrinsics that these announce, so set only the ones
    // for which the built-in headers have them.
    for name in preprocess_driver::AARCH64_UNSUPPORTED_FEATURE_MACROS
        .iter()
        .chain(preprocess_driver::X86_UNSUPPORTED_FEATURE_MACROS)
    {
        args.push(OsString::from(format!("-U{name}")));
    }
    for (name, value) in cpu_features::feature_macros(target, flags) {
        args.push(OsString::from(format!("-D{name}={value}")));
    }
    if target.arch == Arch::AArch64 {
        for (name, value) in preprocess_driver::aarch64_identity_macros(target) {
            args.push(OsString::from(format!("-U{name}")));
            args.push(OsString::from(format!("-D{name}={value}")));
        }
    }
    args.push(OsString::from(format!(
        "-D__LDBL_MAX__={}",
        target_long_double_max_macro(target)
    )));

    match target.arch {
        Arch::I386 | Arch::Code16 => {
            args.extend(
                [
                    "-U__LP64__",
                    "-U_LP64",
                    "-U__SIZEOF_INT128__",
                    "-D__i386__=1",
                    "-D__ILP32__=1",
                    "-D_ILP32=1",
                ]
                .map(OsString::from),
            );
            for (name, value) in preprocess_driver::ilp32_macros() {
                args.push(OsString::from(format!("-U{name}")));
                args.push(OsString::from(format!("-D{name}={value}")));
            }
            for name in ["INT64", "INTMAX"] {
                for (prefix, suffix) in [("", "LL"), ("U", "ULL")] {
                    let macro_name = format!("__{prefix}{name}_C");
                    args.push(OsString::from(format!("-U{macro_name}")));
                    args.push(OsString::from(format!("-D{macro_name}(c)=c ## {suffix}")));
                }
            }
        }
        Arch::Riscv64 => {
            args.extend(
                [
                    "-D__riscv=1",
                    "-D__CHAR_UNSIGNED__=1",
                    "-D__riscv_xlen=64",
                    "-U__riscv_float_abi_double",
                    "-U__riscv_float_abi_soft",
                    "-U__riscv_flen",
                    "-D__riscv_mul=1",
                    "-D__riscv_div=1",
                    "-D__riscv_atomic=1",
                    "-D__riscv_compressed=1",
                ]
                .map(OsString::from),
            );
            if general_regs_only(flags, true) {
                args.push("-D__riscv_float_abi_soft=1".into());
            } else {
                args.push("-D__riscv_float_abi_double=1".into());
                args.push("-D__riscv_flen=64".into());
            }
        }
        Arch::X86_64 => {
            args.push(OsString::from("-D__x86_64__=1"));
            args.push(OsString::from("-D__amd64__=1"));
        }
        Arch::AArch64 => {
            args.push(OsString::from("-D__aarch64__=1"));
            args.push(OsString::from("-D__arm64__=1"));
        }
    }

    match target.os {
        TargetOs::Linux => {
            args.push(OsString::from("-D__linux__=1"));
            args.push(OsString::from("-D__linux=1"));
            args.push(OsString::from("-Dlinux=1"));
            args.push(OsString::from("-D__ELF__=1"));
        }
        TargetOs::MacOs => {
            args.push(OsString::from("-D__APPLE__=1"));
            args.push(OsString::from("-D__MACH__=1"));
            args.push(OsString::from("-D__APPLE_CC__=6000"));
            args.push(OsString::from("-D__APPLE_CPP__=1"));
        }
    }

    args
}

pub fn can_assemble_on_host(target: &Target) -> bool {
    target.can_use_host_driver()
}

pub fn stage_accepts_output(stage: &Stage) -> bool {
    stage.accepts_output()
}

pub fn output_requires_single_input(stage: &Stage) -> bool {
    stage.output_requires_single_input()
}

/// Writes the object for generated assembly with the built-in assembler. If
/// that has no support for something in it, returns false, and the caller has
/// to use the host's assembler.
fn assemble_built_in(assembly: &str, object: &str, target: &Target, debug: bool) -> bool {
    let assembled = std::fs::read_to_string(assembly)
        .map_err(|err| err.to_string())
        .and_then(|text| rnqcc::assembler::assemble(&text, target))
        .and_then(|bytes| write_output_bytes(object, &bytes));
    if let (Err(reason), true) = (&assembled, debug) {
        eprintln!("rnqcc: note: using the host's assembler for {assembly}: {reason}");
    }
    assembled.is_ok()
}

/// The inputs of a link, with generated assembly files replaced by objects
/// where possible.
fn assemble_inputs(inputs: &[DriverArtifact], target: &Target, debug: bool) -> Vec<DriverArtifact> {
    let assemble = |artifact: &DriverArtifact| {
        if !artifact.generated || extension(&artifact.path) != "s" {
            return None;
        }
        let object = temp_path_for(&artifact.path, 0, "o").ok()?;
        let done = assemble_built_in(&artifact.path, &object, target, debug);
        let unused = if done { &artifact.path } else { &object };
        let _ = std::fs::remove_file(unused);
        done.then_some(object)
    };
    inputs
        .iter()
        .map(|artifact| DriverArtifact {
            src: artifact.src.clone(),
            path: assemble(artifact).unwrap_or_else(|| artifact.path.clone()),
            generated: artifact.generated,
            unit: None,
        })
        .collect()
}

pub struct LinkInvocation<'a> {
    cc: &'a str,
    inputs: &'a [DriverArtifact],
    output: &'a str,
    target: &'a Target,
    sysroot: Option<&'a str>,
    nostdlib: bool,
    nodefaultlibs: bool,
    linker_args: &'a [OsString],
    cleanup: bool,
}

pub fn assemble_and_link(invocation: LinkInvocation<'_>) -> Result<(), String> {
    let mut args: Vec<OsString> = gcc_arch_args(invocation.target)
        .into_iter()
        .map(OsString::from)
        .collect();
    args.extend(
        invocation
            .inputs
            .iter()
            .map(|artifact| OsString::from(&artifact.path)),
    );
    if let Some(sysroot) = invocation.sysroot {
        args.extend([OsString::from("--sysroot"), OsString::from(sysroot)]);
    }
    if invocation.nostdlib {
        args.push(OsString::from("-nostdlib"));
    }
    if invocation.nodefaultlibs {
        args.push(OsString::from("-nodefaultlibs"));
    }
    if invocation.target.os == TargetOs::Linux
        && !invocation
            .linker_args
            .iter()
            .any(|arg| arg == "-pie" || arg == "-no-pie" || arg == "-shared")
    {
        args.push(OsString::from("-no-pie"));
    }
    args.extend(invocation.linker_args.iter().cloned());
    args.extend([OsString::from("-o"), OsString::from(invocation.output)]);
    let result = run_command(invocation.cc, args);

    if invocation.cleanup {
        for artifact in invocation.inputs {
            if artifact.generated {
                let _ = std::fs::remove_file(&artifact.path);
            }
        }
    }
    result
}

pub struct DriverOptions<'a> {
    target: Target,
    debug: bool,
    stage: Stage,
    sources: &'a [&'a str],
    language: Option<&'a str>,
    output: Option<&'a str>,
    opt_flags: &'a optimize::OptimizationFlags,
    cc: &'a str,
    no_coalescing: bool,
    instrument_functions: bool,
    permissive: bool,
    keep_temps: bool,
    internal_cpp: bool,
    native_elf: bool,
    include_paths: IncludePaths,
    macro_includes: Vec<PathBuf>,
    forced_includes: Vec<PathBuf>,
    cli_macros: Vec<preprocess_driver::CliMacro>,
    dumps: compile::DumpOptions,
    warnings: compile::WarningOptions,
    dependency_options: DependencyOptions,
    dump_macros: bool,
    suppress_preprocessed_output: bool,
    trace_includes: bool,
    line_markers: bool,
    sysroot: Option<&'a str>,
    nostdlib: bool,
    nodefaultlibs: bool,
    linker_args: Vec<OsString>,
    assembler_args: Vec<OsString>,
    extra_preprocessor_args: Vec<OsString>,
    /// Join the inputs of a link.
    lto: bool,
    /// Options to repeat when a source is compiled again for a link.
    lto_args: Option<Vec<String>>,
    /// Original names of the sources, which are to be compiled as one.
    lto_origins: Vec<String>,
    lto_whole_program: bool,
}

pub struct DriverArtifact {
    src: String,
    path: String,
    generated: bool,
    unit: Option<lto::Unit>,
}

/// Merge `-D` and `-U` values back into command-line order.
fn ordered_cli_macros(matches: &clap::ArgMatches) -> Vec<preprocess_driver::CliMacro> {
    use preprocess_driver::CliMacro;
    let mut ordered: Vec<(usize, CliMacro)> = Vec::new();
    for (id, make) in [
        ("define", CliMacro::Define as fn(String) -> CliMacro),
        ("undefine", CliMacro::Undef as fn(String) -> CliMacro),
    ] {
        if let (Some(values), Some(indices)) =
            (matches.get_many::<String>(id), matches.indices_of(id))
        {
            ordered.extend(
                indices
                    .zip(values)
                    .map(|(index, value)| (index, make(value.clone()))),
            );
        }
    }
    ordered.sort_by_key(|(index, _)| *index);
    ordered
        .into_iter()
        .map(|(_, cli_macro)| cli_macro)
        .collect()
}

/// Whether the last vectorization flag, if any, turns it on.
fn vectorization_flag(args: &[OsString]) -> Option<bool> {
    args.iter().rev().find_map(|arg| match arg.to_str()? {
        "-ftree-vectorize" | "-ftree-loop-vectorize" | "-fvectorize" => Some(true),
        "-fno-tree-vectorize" | "-fno-tree-loop-vectorize" | "-fno-vectorize" => Some(false),
        _ => None,
    })
}

/// Which reorderings the arithmetic flags allow; the last flag wins.
fn vectorizer_options(args: &[OsString]) -> optimize::vectorize::Options {
    let mut options = optimize::vectorize::Options::default();
    for arg in args.iter().filter_map(|arg| arg.to_str()) {
        match arg {
            "-ffast-math" | "-fassociative-math" | "-funsafe-math-optimizations" => {
                options.reassociate = true
            }
            "-fno-fast-math" | "-fno-associative-math" | "-fno-unsafe-math-optimizations" => {
                options.reassociate = false
            }
            "-fwrapv" | "-fno-strict-overflow" => options.wrapv = true,
            "-fno-wrapv" | "-fstrict-overflow" => options.wrapv = false,
            _ => {}
        }
    }
    options
}

/// Whether `extern inline`/`inline` follow GNU89 rules: C90 modes, or an
/// explicit `-fgnu89-inline` (the last of it and `-fno-gnu89-inline` wins).
fn gnu89_inline_semantics(preprocessor_args: &[OsString]) -> bool {
    let mut gnu89 = false;
    for arg in preprocessor_args.iter().filter_map(|arg| arg.to_str()) {
        if let Some(standard) = arg.strip_prefix("-std=") {
            gnu89 = matches!(
                standard,
                "c89" | "c90" | "iso9899:1990" | "iso9899:199409" | "gnu89" | "gnu90"
            );
        } else if arg == "-ansi" {
            gnu89 = true;
        }
    }
    for arg in preprocessor_args.iter().filter_map(|arg| arg.to_str()) {
        match arg {
            "-fgnu89-inline" => gnu89 = true,
            "-fno-gnu89-inline" => gnu89 = false,
            _ => {}
        }
    }
    gnu89
}

/// Environment variable recording how many rnqcc processes are on the current
/// process chain. rnqcc exports it (incremented) to every child it spawns.
const NESTING_ENV: &str = "RNQCC_NESTING_DEPTH";
/// Refuse to run beyond this depth: an explicit `--cc` or a `$CC` wrapper that
/// escaped [`cc_refers_to_self`] would otherwise fork without bound.
const MAX_NESTING_DEPTH: u32 = 4;
static NESTING_DEPTH: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

/// Record this process's nesting depth and export it for child processes.
/// Must run before any threads are spawned.
pub fn enter_nesting_level() -> Result<(), String> {
    let depth = std::env::var(NESTING_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if depth >= MAX_NESTING_DEPTH {
        return Err(format!(
            "rnqcc invoked itself recursively {depth} times; the external compiler \
             driver (`--cc` or `$CC`) appears to run rnqcc"
        ));
    }
    let _ = NESTING_DEPTH.set(depth);
    std::env::set_var(NESTING_ENV, (depth + 1).to_string());
    Ok(())
}

/// When an rnqcc process runs another rnqcc as its external driver (through
/// `$CC` naming an opaque wrapper script), the inner process was handed GCC
/// driver arguments for preprocessing, assembling, or linking. Re-interpreting
/// them would apply rnqcc's own target macro adjustments a second time, so
/// forward them unchanged to the default driver and report its exit status.
pub fn forward_nested_driver_invocation() -> Option<i32> {
    if !running_nested() {
        return None;
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let status = std::process::Command::new(DEFAULT_DRIVER)
        .args(&args)
        .status();
    Some(match status {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("rnqcc: failed to run {DEFAULT_DRIVER}: {err}");
            1
        }
    })
}

/// External driver used when neither `--cc` nor a usable `$CC` is given.
const DEFAULT_DRIVER: &str = "gcc";

/// True when this rnqcc was started (directly or through wrappers) by another
/// rnqcc acting as a driver: `$CC` must then not be trusted as a driver because
/// it is almost certainly what invoked us.
fn running_nested() -> bool {
    NESTING_DEPTH.get().is_some_and(|depth| *depth > 0)
}

/// Build systems export `CC=<this compiler>` (or a wrapper script around it).
/// Using that as the external preprocessor/assembler/linker driver would make
/// rnqcc invoke itself without end, so `$CC` is ignored when it resolves to
/// rnqcc: the same executable, or a `#!` wrapper script that runs a command named `rnqcc`.
fn cc_refers_to_self(cc: &str) -> bool {
    // Quiet Makefiles can export CC as a status message followed by the
    // actual driver. Inspect the command without executing any shell text.
    let command = cc.rsplit_once(';').map_or(cc, |(_, tail)| tail);
    let program = command.split_whitespace().next().unwrap_or(command);
    let resolved = if program.contains('/') {
        Some(std::path::PathBuf::from(program))
    } else {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(program))
                .find(|candidate| candidate.is_file())
        })
    };
    let Some(resolved) = resolved else {
        return false;
    };
    if let (Ok(a), Ok(b)) = (resolved.canonicalize(), std::env::current_exe()) {
        if b.canonicalize().is_ok_and(|b| a == b) {
            return true;
        }
    }
    // A wrapper script (`#!` + mention of rnqcc) forwards to this compiler.
    let mut head = Vec::new();
    std::fs::File::open(&resolved)
        .and_then(|file| file.take(8192).read_to_end(&mut head))
        .is_ok_and(|_| {
            head.starts_with(b"#!")
                && String::from_utf8_lossy(&head)
                    .split_whitespace()
                    .any(|token| {
                        let token = token.trim_matches(|c| c == '"' || c == '\'' || c == ';');
                        Path::new(token)
                            .file_name()
                            .is_some_and(|name| name == "rnqcc")
                    })
        })
}

pub fn quote_make_word(value: &str) -> String {
    quote_make_path(value, true)
}

fn quote_make_prerequisite(value: &str) -> String {
    quote_make_path(value, false)
}

fn quote_make_path(value: &str, target: bool) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' | '#' => {
                out.push('\\');
                out.push(ch);
            }
            '%' if target => out.push_str("\\%"),
            '$' => out.push_str("$$"),
            '\\' => {
                let mut count = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    count += 1;
                }
                let quoted_next = chars.peek().is_none()
                    || matches!(chars.peek(), Some(' ' | '\t' | '#'))
                    || (target && chars.peek() == Some(&'%'));
                out.extend(std::iter::repeat_n(
                    '\\',
                    if quoted_next { count * 2 } else { count },
                ));
            }
            _ => out.push(ch),
        }
    }
    out
}

pub fn dependency_target(src: &str, options: &DependencyOptions) -> String {
    if !options.targets.is_empty() {
        return options.targets.join(" ");
    }
    quote_make_word(&default_output_name(src, "o"))
}

pub fn dependency_rule(src: &str, dependencies: &[PathBuf], options: &DependencyOptions) -> String {
    let mut parts = Vec::with_capacity(dependencies.len() + 1);
    parts.push(quote_make_prerequisite(src));
    let mut seen = HashSet::with_capacity(dependencies.len() + 1);
    seen.insert(PathBuf::from(src));
    let mut unique_dependencies = Vec::with_capacity(dependencies.len());
    for dep in dependencies {
        if seen.insert(dep.clone()) {
            parts.push(quote_make_prerequisite(&dep.to_string_lossy()));
            unique_dependencies.push(dep);
        }
    }
    let mut rule = format!("{}: {}\n", dependency_target(src, options), parts.join(" "));
    if options.phony_targets {
        for dep in unique_dependencies {
            rule.push('\n');
            rule.push_str(&quote_make_word(&dep.to_string_lossy()));
            rule.push_str(":\n");
        }
    }
    rule
}

pub fn emit_dependency_rule(
    src: &str,
    dependencies: &[PathBuf],
    options: &DependencyOptions,
    output: Option<&str>,
) -> Result<(), String> {
    let rule = dependency_rule(src, dependencies, options);
    match options.file.as_deref().or(output) {
        Some(path) if path != "-" => write_text_output(path, &rule),
        _ => std::io::stdout()
            .lock()
            .write_all(rule.as_bytes())
            .map_err(|err| format!("could not write dependencies to stdout: {err}")),
    }
}

pub fn write_dependency_side_effect(
    src: &str,
    dependencies: &[PathBuf],
    options: &DependencyOptions,
    output: Option<&str>,
) -> Result<Option<String>, String> {
    let mut adjusted = options.clone();
    if adjusted.targets.is_empty() {
        if let Some(output) = output {
            adjusted.targets.push(quote_make_word(output));
        }
    }
    let path = adjusted.file.clone().unwrap_or_else(|| match output {
        Some(output) => replace_extension(output, "d"),
        None => default_output_name(src, "d"),
    });
    let rule = dependency_rule(src, dependencies, &adjusted);
    if path == "-" {
        Ok(Some(rule))
    } else {
        write_text_output(&path, &rule)?;
        Ok(None)
    }
}

fn pic_flag(s: &str) -> Option<bool> {
    match s {
        "-fPIC" | "-fpic" | "-fPIE" | "-fpie" => Some(true),
        "-fno-PIC" | "-fno-pic" | "-fno-PIE" | "-fno-pie" => Some(false),
        _ => None,
    }
}

// The last -mabi= wins. Keep preprocessing, assembly and C code generation
// in sync when a build system appends flags to its toolchain defaults.
fn general_regs_only(flags: &[OsString], riscv: bool) -> bool {
    flags.iter().any(|s| s == "-mgeneral-regs-only")
        || (riscv
            && flags
                .iter()
                .rev()
                .find_map(|a| a.to_str()?.strip_prefix("-mabi="))
                == Some("lp64"))
}

fn integrated_assembly(
    target: Target,
    path: &str,
    output: &str,
    flags: &[OsString],
    march: Option<&str>,
) -> Result<(), String> {
    let source = if path == "-" {
        let mut bytes = Vec::new();
        std::io::stdin()
            .lock()
            .read_to_end(&mut bytes)
            .map_err(|err| format!("reading assembly: {err}"))?;
        bytes
    } else {
        std::fs::read(path).map_err(|err| format!("could not read {path}: {err}"))?
    };
    let opts = compile::CompatibilityOptions {
        general_regs_only: general_regs_only(flags, target.arch == Arch::Riscv64),
        ..Default::default()
    };
    let object = rnqcc::backend::llvm::Machine::new(target, opts)?.assemble_for(&source, march)?;
    if output == "-" {
        std::io::stdout()
            .write_all(&object)
            .map_err(|e| e.to_string())
    } else {
        write_output_bytes(output, &object)
    }
}

pub fn driver(options: DriverOptions<'_>) -> Result<(), String> {
    let DriverOptions {
        native_elf,
        target,
        debug,
        stage,
        sources,
        language,
        output,
        opt_flags,
        cc,
        no_coalescing,
        instrument_functions,
        permissive,
        keep_temps,
        internal_cpp,
        include_paths,
        macro_includes,
        forced_includes,
        cli_macros,
        dumps,
        warnings,
        dependency_options,
        dump_macros,
        suppress_preprocessed_output,
        trace_includes,
        line_markers,
        sysroot,
        nostdlib,
        nodefaultlibs,
        linker_args,
        assembler_args,
        extra_preprocessor_args,
        lto,
        lto_args,
        lto_origins,
        lto_whole_program,
    } = options;

    let input_kinds: Vec<InputKind> = sources
        .iter()
        .map(|src| input_kind(src, language))
        .collect::<Result<_, _>>()?;
    let asm_cpp = |src: &str| {
        language == Some("assembler-with-cpp")
            || (matches!(language, None | Some("none")) && extension(src) == "S")
    };
    let single_source = sources
        .iter()
        .zip(&input_kinds)
        .filter(|(src, kind)| is_compilable_c_input(**kind) || asm_cpp(src))
        .count()
        == 1;

    for (src, kind) in sources.iter().zip(input_kinds.iter().copied()) {
        if dependency_options.emit && !is_compilable_c_input(kind) && !asm_cpp(src) {
            return Err(format!(
                "dependency generation is only supported for C inputs: {}",
                src
            ));
        }
    }

    if sources.iter().filter(|src| **src == "-").count() > 1 {
        return Err("stdin may only be used once".to_string());
    }

    if dependency_options.file.is_some()
        && (dependency_options.emit || dependency_options.side_effect)
        && sources.len() != 1
    {
        return Err("-MF requires exactly one input file".to_string());
    }

    if output.is_some() && !stage_accepts_output(&stage) {
        return Err("-o is only valid when producing preprocessed source, assembly, an object file, or an executable".to_string());
    }

    let join_sources = !lto_origins.is_empty();
    if join_sources && lto_origins.len() != sources.len() {
        return Err("--lto-origin must be given for every input".to_string());
    }
    if output.is_some()
        && sources.len() != 1
        && !join_sources
        && output_requires_single_input(&stage)
    {
        let mode = match stage {
            Stage::Preprocess => "-E",
            Stage::Assembly => "-S",
            Stage::Object => "-c",
            _ => {
                return Err(
                    "internal error: output stage does not require a single input".to_string(),
                )
            }
        };
        return Err(format!("-o with {} requires exactly one input file", mode));
    }

    if native_elf
        && (stage != Stage::Object
            || target.os != TargetOs::Linux
            || input_kinds.contains(&InputKind::Assembly))
    {
        return Err("--native-elf requires -c and Linux C inputs".into());
    }
    let enabled_flag = |on: &str, off: &str| {
        extra_preprocessor_args
            .iter()
            .rev()
            .filter_map(|s| s.to_str())
            .find(|s| *s == on || *s == off)
            == Some(on)
    };
    let visibility = extra_preprocessor_args
        .iter()
        .rev()
        .filter_map(|s| s.to_str())
        .find_map(|s| s.strip_prefix("-fvisibility="))
        .map(|s| ElfVisibility::parse(s).ok_or_else(|| format!("unsupported visibility '{s}'")))
        .transpose()?
        .unwrap_or_default();
    let integrated_as = native_elf
        || target.arch.uses_llvm()
        || (target.os == TargetOs::Linux
            && extra_preprocessor_args
                .iter()
                .rev()
                .filter_map(|a| a.to_str())
                .find(|a| matches!(*a, "-fintegrated-as" | "-fno-integrated-as"))
                == Some("-fintegrated-as"));
    // Debug information needs the host's assembler.
    let built_in_as = rnqcc::assembler::supports(&target)
        && !integrated_as
        && !dumps.debug_info
        && assembler_args.is_empty()
        && extra_preprocessor_args
            .iter()
            .rev()
            .find(|arg| *arg == "-fintegrated-as" || *arg == "-fno-integrated-as")
            .is_none_or(|arg| arg == "-fintegrated-as");
    let assembler_arch = if target.arch == Arch::AArch64 {
        assembler_args
            .iter()
            .rev()
            .chain(extra_preprocessor_args.iter().rev())
            .find_map(|a| a.to_str()?.strip_prefix("-march="))
    } else {
        None
    };
    if integrated_as
        && stage == Stage::Object
        && assembler_args.iter().any(|a| {
            a.to_str().and_then(pic_flag).is_none()
                && !(assembler_arch.is_some() && a.to_string_lossy().starts_with("-march="))
        })
    {
        return Err("the integrated assembler does not take external -Wa options".into());
    }
    if matches!(stage, Stage::Object | Stage::Executable)
        && !can_assemble_on_host(&target)
        && !(stage == Stage::Object && integrated_as)
    {
        return Err(format!(
            "cannot assemble or link target {} with the host compiler driver; use -S to emit assembly",
            target.triple_name()
        ));
    }

    let mut compiled = Vec::new();
    let mut deferred_stdout_dependency = None;

    // Preprocessed assembly goes straight to the host driver, bypassing
    // the C preprocessing stage. Preserve its search paths and macro order.
    let assembly_cpp_args = || {
        let mut args =
            preprocess_driver::include_args(&include_paths, &macro_includes, &forced_includes);
        args.extend(extra_preprocessor_args.iter().cloned());
        args.extend(
            cli_macros
                .iter()
                .flat_map(preprocess_driver::CliMacro::driver_args),
        );
        if dependency_options.side_effect {
            args.push(OsString::from(if dependency_options.user_only {
                "-MMD"
            } else {
                "-MD"
            }));
            if let Some(file) = &dependency_options.file {
                args.extend(["-MF".into(), file.into()]);
            }
            for target in &dependency_options.targets {
                args.extend(["-MT".into(), target.into()]);
            }
            if dependency_options.phony_targets {
                args.push("-MP".into());
            }
        }
        args
    };
    for (index, src) in sources.iter().enumerate() {
        let kind = input_kinds[index];
        let preprocess_asm = kind == InputKind::Assembly
            && asm_cpp(src)
            && (internal_cpp
                || integrated_as
                || dependency_options.emit
                || matches!(stage, Stage::Preprocess | Stage::Assembly));
        if is_linker_input(kind) && !preprocess_asm {
            match stage {
                Stage::Executable => {
                    compiled.push(DriverArtifact {
                        src: src.to_string(),
                        path: src.to_string(),
                        generated: false,
                        unit: None,
                    });
                    continue;
                }
                Stage::Object if kind == InputKind::Assembly => {
                    compiled.push(DriverArtifact {
                        src: src.to_string(),
                        path: src.to_string(),
                        generated: false,
                        unit: None,
                    });
                    continue;
                }
                Stage::Assembly if kind == InputKind::Assembly => {
                    compiled.push(DriverArtifact {
                        src: src.to_string(),
                        path: src.to_string(),
                        generated: false,
                        unit: None,
                    });
                    continue;
                }
                _ => {
                    if let Err(error) = ensure_compilable_c_input(kind, &stage) {
                        cleanup_generated_artifacts(&compiled, keep_temps);
                        return Err(error);
                    }
                }
            }
        }
        let preprocessed_name = match preprocess(PreprocessInvocation {
            src,
            index,
            language: if preprocess_asm {
                Some("assembler-with-cpp")
            } else {
                language
            },
            keep_temps,
            cc,
            internal_cpp,
            include_paths: &include_paths,
            macro_includes: &macro_includes,
            forced_includes: &forced_includes,
            cli_macros: &cli_macros,
            target: &target,
            dependency_options: &dependency_options,
            dump_macros,
            suppress_preprocessed_output,
            trace_includes,
            line_markers: line_markers && (!preprocess_asm || stage == Stage::Preprocess),
            sysroot,
            extra_preprocessor_args: &extra_preprocessor_args,
        }) {
            Ok(preprocessed_name) => preprocessed_name,
            Err(error) => {
                cleanup_generated_artifacts(&compiled, keep_temps);
                return Err(error);
            }
        };
        if dependency_options.emit && !dependency_options.side_effect {
            if let Err(error) = emit_dependency_rule(
                src,
                &preprocessed_name.dependencies,
                &dependency_options,
                output,
            ) {
                cleanup_generated_artifact(
                    &preprocessed_name.path,
                    preprocessed_name.generated,
                    keep_temps,
                );
                return Err(error);
            }
            cleanup_generated_artifact(
                &preprocessed_name.path,
                preprocessed_name.generated,
                keep_temps,
            );
            continue;
        }
        if dependency_options.side_effect {
            let result = write_dependency_side_effect(
                src,
                &preprocessed_name.dependencies,
                &dependency_options,
                if single_source { output } else { None },
            );
            match result {
                Ok(Some(rule))
                    if (stage == Stage::Preprocess && output.is_none_or(|path| path == "-"))
                        || (stage == Stage::Assembly && output == Some("-")) =>
                {
                    deferred_stdout_dependency = Some(rule);
                }
                Ok(Some(rule)) => {
                    if let Err(error) = std::io::stdout().lock().write_all(rule.as_bytes()) {
                        cleanup_generated_artifact(
                            &preprocessed_name.path,
                            preprocessed_name.generated,
                            keep_temps,
                        );
                        return Err(format!("could not write dependencies to stdout: {error}"));
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    cleanup_generated_artifact(
                        &preprocessed_name.path,
                        preprocessed_name.generated,
                        keep_temps,
                    );
                    return Err(error);
                }
            }
        }
        if stage == Stage::Preprocess || preprocess_asm {
            let mut artifact = DriverArtifact {
                src: src.to_string(),
                path: preprocessed_name.path,
                generated: preprocessed_name.generated,
                unit: None,
            };
            if preprocess_asm && stage == Stage::Assembly && output.is_none() {
                let dest = default_output_name(src, "s");
                if same_existing_path(src, &dest) {
                    cleanup_generated_artifact(&artifact.path, true, keep_temps);
                    cleanup_generated_artifacts(&compiled, keep_temps);
                    return Err(format!("assembly output would overwrite input {src}"));
                }
                if let Err(err) = move_or_copy_output(&artifact.path, &dest) {
                    cleanup_generated_artifact(&artifact.path, true, keep_temps);
                    cleanup_generated_artifacts(&compiled, keep_temps);
                    return Err(err);
                }
                artifact.path = dest;
                artifact.generated = false;
            }
            compiled.push(artifact);
            continue;
        }
        let x86_extensions = cpu_features::x86_extensions(&target, &extra_preprocessor_args);
        let joined: Vec<(String, String)> = sources
            .iter()
            .zip(&lto_origins)
            .skip(1)
            .map(|(path, origin)| (path.to_string(), origin.clone()))
            .collect();
        let lto_args = lto_args
            .as_ref()
            .filter(|_| matches!(stage, Stage::Object | Stage::Executable) && !integrated_as);
        let mut source_text = String::new();
        let mut assembly_name = match do_compile(CompileInvocation {
            stage: &stage,
            preprocessed_src: &preprocessed_name.path,
            origin: lto_origins.first().map_or(src, String::as_str),
            joined: &joined,
            whole_program: lto_whole_program,
            source_text: lto_args.is_some().then_some(&mut source_text),
            target: &target,
            opt_flags,
            no_coalescing,
            instrument_functions,
            permissive,
            gnu_inline_mode: gnu89_inline_semantics(&extra_preprocessor_args),
            short_wchar: short_wchar_enabled(&extra_preprocessor_args),
            unsigned_char: char_signedness(&extra_preprocessor_args),
            integrated_as,
            assembler_arch,
            visibility,
            function_sections: enabled_flag("-ffunction-sections", "-fno-function-sections"),
            data_sections: enabled_flag("-fdata-sections", "-fno-data-sections"),
            native_elf,
            pic: extra_preprocessor_args
                .iter()
                .rev()
                .filter_map(|a| a.to_str())
                .find_map(pic_flag)
                .unwrap_or(false),
            no_jump_tables: extra_preprocessor_args
                .iter()
                .rev()
                .filter_map(|a| a.to_str())
                .find(|s| matches!(*s, "-fno-jump-tables" | "-fjump-tables"))
                == Some("-fno-jump-tables"),
            regparm: extra_preprocessor_args
                .iter()
                .rev()
                .find_map(|a| a.to_str()?.strip_prefix("-mregparm="))
                .map(|x| {
                    x.parse::<u8>()
                        .ok()
                        .filter(|n| *n <= 3)
                        .ok_or("expected -mregparm=0..3")
                })
                .transpose()?
                .unwrap_or(0),
            no_unwind_tables: {
                let preference = |on: &str, off: &str| {
                    extra_preprocessor_args
                        .iter()
                        .rev()
                        .find(|arg| *arg == on || *arg == off)
                        .map(|arg| arg == on)
                };
                let sync = preference("-funwind-tables", "-fno-unwind-tables");
                let asynchronous = preference(
                    "-fasynchronous-unwind-tables",
                    "-fno-asynchronous-unwind-tables",
                );
                (sync.is_some() || asynchronous.is_some())
                    && !sync.unwrap_or(false)
                    && !asynchronous.unwrap_or(false)
            },
            vectorizer: vectorizer_options(&extra_preprocessor_args),
            avx: x86_extensions.contains("avx"),
            no_vector_registers: target.arch == Arch::X86_64 && !x86_extensions.contains("sse2"),
            frame_pointer: extra_preprocessor_args
                .iter()
                .rev()
                .find(|arg| *arg == "-fomit-frame-pointer" || *arg == "-fno-omit-frame-pointer")
                .is_some_and(|arg| arg == "-fno-omit-frame-pointer"),
            no_sibling_calls: extra_preprocessor_args
                .iter()
                .rev()
                .find(|arg| {
                    *arg == "-foptimize-sibling-calls" || *arg == "-fno-optimize-sibling-calls"
                })
                .is_some_and(|arg| arg == "-fno-optimize-sibling-calls"),
            kernel_code_model: extra_preprocessor_args
                .iter()
                .rev()
                .find(|arg| arg.to_string_lossy().starts_with("-mcmodel="))
                .is_some_and(|arg| arg == "-mcmodel=kernel"),
            general_regs_only: general_regs_only(
                &extra_preprocessor_args,
                target.arch == Arch::Riscv64,
            ),
            freestanding: extra_preprocessor_args
                .iter()
                .any(|arg| arg == "-ffreestanding"),
            no_builtin: extra_preprocessor_args
                .iter()
                .filter_map(|arg| arg.to_str())
                .any(|arg| {
                    matches!(arg, "-ffreestanding" | "-fno-builtin")
                        || arg.starts_with("-fno-builtin-")
                }),
            keep_temps,
            cleanup_preprocessed: preprocessed_name.generated,
            dumps,
            warnings,
        }) {
            Ok(assembly_name) => assembly_name,
            Err(error) => {
                cleanup_generated_artifacts(&compiled, keep_temps);
                return Err(error);
            }
        };
        let unit = lto_args.map(|args| lto::Unit {
            args: args.clone(),
            origin: src.to_string(),
            source: source_text,
        });
        let mut assembly_generated = true;
        if stage == Stage::Assembly && output.is_none() {
            let final_asm = default_output_name(src, "s");
            if let Err(error) = move_or_copy_output(&assembly_name, &final_asm) {
                cleanup_generated_artifact(&assembly_name, true, keep_temps);
                return Err(error);
            }
            assembly_name = final_asm;
            assembly_generated = false;
        }
        compiled.push(DriverArtifact {
            src: src.to_string(),
            path: assembly_name,
            generated: assembly_generated,
            unit,
        });
        if join_sources {
            break;
        }
    }

    if dependency_options.emit && !dependency_options.side_effect {
        return Ok(());
    }

    if stage == Stage::Preprocess {
        if let Some(output_file) = output.filter(|path| *path != "-") {
            if compiled.len() != 1 {
                cleanup_generated_artifacts(&compiled, keep_temps);
                return Err("-o with -E requires exactly one input file".to_string());
            }
            if compiled[0].generated {
                if let Err(error) = move_or_copy_output(&compiled[0].path, output_file) {
                    cleanup_generated_artifact(&compiled[0].path, true, keep_temps);
                    return Err(error);
                }
            } else {
                copy_output(&compiled[0].path, output_file)?;
            }
        } else {
            for artifact in &compiled {
                let result = write_file_to_stdout(&artifact.path, true);
                cleanup_generated_artifact(&artifact.path, artifact.generated, keep_temps);
                result?;
            }
            if let Some(rule) = deferred_stdout_dependency {
                std::io::stdout()
                    .lock()
                    .write_all(rule.as_bytes())
                    .map_err(|error| format!("could not write dependencies to stdout: {error}"))?;
            }
        }
    } else if stage == Stage::Assembly {
        if let Some(output_file) = output {
            if compiled.len() != 1 {
                cleanup_generated_artifacts(&compiled, keep_temps);
                return Err("-o with -S requires exactly one input file".to_string());
            }
            if output_file == "-" {
                let artifact = &compiled[0];
                let result = write_file_to_stdout(&artifact.path, false);
                cleanup_generated_artifact(&artifact.path, artifact.generated, keep_temps);
                result?;
                if let Some(rule) = deferred_stdout_dependency {
                    std::io::stdout()
                        .lock()
                        .write_all(rule.as_bytes())
                        .map_err(|error| {
                            format!("could not write dependencies to stdout: {error}")
                        })?;
                }
            } else if compiled[0].generated {
                if let Err(error) = move_or_copy_output(&compiled[0].path, output_file) {
                    cleanup_generated_artifact(&compiled[0].path, true, keep_temps);
                    return Err(error);
                }
            } else {
                copy_output(&compiled[0].path, output_file)?;
            }
        }
    } else if stage == Stage::Object {
        if output.is_some() && compiled.len() != 1 {
            cleanup_generated_artifacts(&compiled, keep_temps);
            return Err("-o with -c requires exactly one input file".to_string());
        }
        // Assemble each .s to .o
        for artifact in &compiled {
            let obj_file = output
                .map(str::to_string)
                .unwrap_or_else(|| default_output_name(&artifact.src, "o"));
            if artifact.generated && extension(&artifact.path) == "o" {
                let result = if obj_file == "-" {
                    write_file_to_stdout(&artifact.path, false)
                } else {
                    move_or_copy_output(&artifact.path, &obj_file)
                };
                if result.is_err() || obj_file == "-" {
                    cleanup_generated_artifact(&artifact.path, true, keep_temps);
                }
                if let Err(err) = result {
                    cleanup_generated_artifacts(&compiled, keep_temps);
                    return Err(err);
                }
                continue;
            }
            if integrated_as {
                let result = integrated_assembly(
                    target,
                    &artifact.path,
                    &obj_file,
                    &extra_preprocessor_args,
                    assembler_arch,
                );
                cleanup_generated_artifact(&artifact.path, artifact.generated, keep_temps);
                if let Err(err) = result {
                    cleanup_generated_artifacts(&compiled, keep_temps);
                    return Err(err);
                }
                continue;
            }
            let stdout_object = if obj_file == "-" {
                let path = match temp_path_for("object-stdout", 0, "o") {
                    Ok(path) => path,
                    Err(error) => {
                        cleanup_generated_artifacts(&compiled, keep_temps || debug);
                        return Err(error);
                    }
                };
                Some((path.clone(), rnqcc::tempfile::TempFile::new(path)))
            } else {
                None
            };
            let assembler_output = stdout_object
                .as_ref()
                .map_or(obj_file.as_str(), |(path, _)| path.as_str());
            let mut args: Vec<OsString> =
                gcc_arch_args(&target).into_iter().map(Into::into).collect();
            args.extend(assembler_args.iter().cloned());
            let ext = extension(&artifact.path);
            if !artifact.generated
                && (language == Some("assembler-with-cpp") || (language.is_none() && ext == "S"))
            {
                args.extend(assembly_cpp_args());
                if let Some(root) = sysroot {
                    args.extend(["-isysroot".into(), root.into()]);
                }
                args.extend(["-x".into(), "assembler-with-cpp".into()]);
            } else if !matches!(ext, "s" | "S") || language == Some("assembler") {
                args.extend(["-x".into(), "assembler".into()]);
            }
            let payload = match &artifact.unit {
                Some(unit) => match unit.append_to(&artifact.path, &target) {
                    Ok(payload) => Some(payload),
                    Err(error) => {
                        cleanup_generated_artifacts(&compiled, keep_temps || debug);
                        return Err(error);
                    }
                },
                None => None,
            };
            args.extend([
                "-c".into(),
                artifact.path.as_str().into(),
                "-o".into(),
                assembler_output.into(),
            ]);
            if built_in_as
                && artifact.generated
                && extension(&artifact.path) == "s"
                && assemble_built_in(&artifact.path, assembler_output, &target, debug)
            {
                if !debug && !keep_temps {
                    let _ = std::fs::remove_file(&artifact.path);
                }
            } else if !debug && !keep_temps {
                let result = run_command(cc, args);
                if artifact.generated {
                    let _ = std::fs::remove_file(&artifact.path);
                }
                if let Err(error) = result {
                    cleanup_generated_artifacts(&compiled, keep_temps);
                    return Err(error);
                }
            } else {
                if let Err(error) = run_command(cc, args) {
                    cleanup_generated_artifacts(&compiled, keep_temps || debug);
                    return Err(error);
                }
            }
            if payload.is_some() {
                lto::seal(assembler_output)?;
            }
            if let Some((path, _guard)) = stdout_object {
                write_file_to_stdout(&path, false)?;
            }
        }
    } else if stage == Stage::Executable {
        // Like cc, an unnamed executable is `a.out` in the working directory
        // (makefiles such as onetrue-awk's expect it).
        let output_file = output.map_or_else(|| "a.out".to_string(), str::to_string);
        let mut linker_args = linker_args;
        if compiled
            .iter()
            .any(|item| !item.generated && extension(&item.path) == "S")
        {
            linker_args.extend(assembly_cpp_args());
        }
        let link = |inputs: &[DriverArtifact]| {
            let objects = (built_in_as && !debug && !keep_temps)
                .then(|| assemble_inputs(inputs, &target, debug));
            assemble_and_link(LinkInvocation {
                cc,
                inputs: objects.as_deref().unwrap_or(inputs),
                output: &output_file,
                target: &target,
                sysroot,
                nostdlib,
                nodefaultlibs,
                linker_args: &linker_args,
                cleanup: !debug && !keep_temps,
            })
        };
        let joined = lto
            .then(|| lto::join(&compiled, &target, &linker_args))
            .flatten();
        if let Some(joined) = joined {
            if link(&joined).is_ok() {
                cleanup_generated_artifacts(&compiled, debug || keep_temps);
                return Ok(());
            }
            eprintln!("rnqcc: note: linking without link-time optimization");
        }
        link(&compiled)?;
    }
    Ok(())
}

/// GNU-style triple reported by `-dumpmachine` for a target.
fn x86_width<'a>(target: Target, args: impl Iterator<Item = &'a str>) -> Target {
    match args
        .filter(|arg| matches!(*arg, "-m16" | "-m32" | "-m64"))
        .last()
    {
        Some("-m16") => Target::code16_linux(),
        Some("-m32") => Target::i386_linux(),
        Some("-m64") if target.arch.is_ilp32() => Target::x86_64_linux(),
        _ => target,
    }
}

fn gnu_triple(target: Target) -> &'static str {
    match target.triple_name() {
        "i386-linux" => "i386-unknown-linux-gnu",
        "i386-16-linux" => "i386-unknown-linux-code16",
        "riscv64-linux" => "riscv64-unknown-linux-gnu",
        "x86_64-linux" => "x86_64-pc-linux-gnu",
        "aarch64-linux" => "aarch64-unknown-linux-gnu",
        "x86_64-macos" => "x86_64-apple-darwin",
        _ => "arm64-apple-darwin",
    }
}

/// Answer GCC driver information queries (`-dumpversion`, `-dumpmachine`,
/// `-print-*`) that build systems issue before compiling anything. Returns
/// `None` when the command line is an ordinary compilation.
fn driver_information_query(args: &[OsString]) -> Option<Result<(), String>> {
    let texts: Vec<&str> = args.iter().skip(1).filter_map(|arg| arg.to_str()).collect();
    let mut target = Target::host();
    let mut cc: Option<String> = None;
    let mut has_input = false;
    let mut index = 0;
    while index < texts.len() {
        let text = texts[index];
        let value = |prefix: &str| text.strip_prefix(prefix).map(str::to_string);
        if matches!(text, "-o" | "-x" | "-I" | "-D" | "-U" | "-arch") {
            index += 2;
            continue;
        }
        if !text.starts_with('-') || text == "-" {
            has_input = true;
        }
        if text == "-t" || text == "--target" || text == "--cc" {
            if let Some(next) = texts.get(index + 1) {
                if text == "--cc" {
                    cc = Some(next.to_string());
                } else if let Some(parsed) = Target::parse(next) {
                    target = parsed;
                }
            }
            index += 2;
            continue;
        }
        if let Some(name) = value("--target=").or_else(|| value("-target=")) {
            if let Some(parsed) = Target::parse(&name) {
                target = parsed;
            }
        } else if let Some(name) = value("--cc=") {
            cc = Some(name);
        }
        index += 1;
    }
    let target = x86_width(target, texts.iter().copied());
    let query = texts.iter().find(|text| {
        matches!(
            **text,
            "-dumpversion"
                | "-dumpfullversion"
                | "-dumpmachine"
                | "-print-search-dirs"
                | "-print-libgcc-file-name"
                | "-print-multi-os-directory"
                | "-print-multi-directory"
                | "-print-multi-lib"
                | "-print-sysroot"
        ) || text.starts_with("-print-prog-name=")
            || text.starts_with("-print-file-name=")
    });
    let Some(query) = query else {
        // `cc -v` with nothing to compile identifies the compiler; configure
        // scripts grep it for "gcc"/"clang" to pick GCC-compatible flags.
        if !has_input && texts.contains(&"-v") {
            eprintln!("rnqcc version 0.2.0 (gcc version 4.2.1 compatible)");
            eprintln!("Target: {}", gnu_triple(target));
            eprintln!("Thread model: posix");
            return Some(Ok(()));
        }
        return None;
    };
    Some(match *query {
        // Matches the predefined __GNUC__/__GNUC_MINOR__/__GNUC_PATCHLEVEL__.
        "-dumpversion" | "-dumpfullversion" => {
            println!("4.2.1");
            Ok(())
        }
        "-dumpmachine" => {
            println!("{}", gnu_triple(target));
            Ok(())
        }
        // Library and program locations belong to the external driver.
        _ => {
            let driver = cc
                .or_else(|| {
                    std::env::var("CC")
                        .ok()
                        .filter(|cc| !running_nested() && !cc_refers_to_self(cc))
                })
                .unwrap_or_else(|| DEFAULT_DRIVER.to_string());
            let mut words = driver.split_whitespace();
            let program = words.next().unwrap_or(DEFAULT_DRIVER);
            match std::process::Command::new(program)
                .args(words)
                .args(target.cc_arch_args())
                .arg(query)
                .status()
            {
                Ok(status) if status.success() => Ok(()),
                Ok(status) => Err(format!("{program} {query} failed ({status})")),
                Err(err) => Err(format!("failed to run {program}: {err}")),
            }
        }
    })
}

mod linux_cc;

pub fn real_main() -> Result<(), String> {
    let raw_args = expand_response_args(std::env::args_os())?;
    if let Some(arch) = raw_args
        .get(1)
        .and_then(|arg| arg.to_str())
        .and_then(|s| s.strip_prefix("--experimental-elf="))
    {
        let debug = raw_args.get(2).is_some_and(|s| s == "-g");
        let [src, flag, out] = &raw_args[2 + usize::from(debug)..] else {
            return Err("usage: rnqcc --experimental-elf=ARCH [-g] INPUT -o OUTPUT".into());
        };
        if flag != "-o" || src == out {
            return Err("expected -o followed by a distinct object path".into());
        }
        let path = src.to_str().ok_or("expected UTF-8 source path")?;
        let source = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        let bytes = rnqcc::backend::native::compile(&source, path, arch, debug)?;
        return write_output_bytes(out.to_str().ok_or("expected UTF-8 object path")?, &bytes);
    }
    if let Ok(target) = std::env::var("RNQCC_LINUX_CC") {
        return linux_cc::run(raw_args, &target);
    }
    compile_args(raw_args)
}

fn compile_args(raw_args: Vec<OsString>) -> Result<(), String> {
    if let Some(result) = driver_information_query(&raw_args) {
        return result;
    }
    let args = normalize_driver_args(raw_args);
    let dependency_targets = crate::dependency_targets_from_args(&args);
    let matches = Command::new("rnqcc")
        .version("0.2.0")
        .author("Dean Menezes")
        .about("A not-quite-C compiler")
        .args_override_self(true)
        .arg(
            Arg::new("stage")
                .long("stage")
                .num_args(1)
                .value_parser(clap::builder::PossibleValuesParser::new(Stage::NAMES))
                .conflicts_with("emit_asm")
                .conflicts_with("compile_only")
                .conflicts_with("preprocess_only")
                .help("Run the specified compiler stage"),
        )
        .arg(
            Arg::new("emit_asm")
                .short('S')
                .action(ArgAction::SetTrue)
                .conflicts_with("compile_only")
                .conflicts_with("preprocess_only")
                .help("Emit assembly (like gcc -S)"),
        )
        .arg(
            Arg::new("compile_only")
                .short('c')
                .action(ArgAction::SetTrue)
                .conflicts_with("emit_asm")
                .conflicts_with("preprocess_only")
                .help("Compile to object file (like gcc -c)"),
        )
        .arg(
            Arg::new("preprocess_only")
                .short('E')
                .action(ArgAction::SetTrue)
                .conflicts_with("emit_asm")
                .conflicts_with("compile_only")
                .help("Emit preprocessed source (like gcc -E)"),
        )
        .arg(
            Arg::new("dep_only")
                .short('M')
                .action(ArgAction::SetTrue)
                .help("Emit makefile dependencies instead of compiling"),
        )
        .arg(
            Arg::new("dep_user_only")
                .long("MM")
                .action(ArgAction::SetTrue)
                .help("Emit makefile dependencies excluding system headers"),
        )
        .arg(
            Arg::new("dep_side_effect")
                .long("MD")
                .action(ArgAction::SetTrue)
                .help("Write makefile dependencies as a side effect"),
        )
        .arg(
            Arg::new("dep_missing_generated")
                .long("MG")
                .action(ArgAction::SetTrue)
                .help("Treat missing headers as generated files in dependency output"),
        )
        .arg(
            Arg::new("dep_side_effect_user")
                .long("MMD")
                .action(ArgAction::SetTrue)
                .help("Write user-header dependencies as a side effect"),
        )
        .arg(
            Arg::new("dep_file")
                .long("MF")
                .num_args(1)
                .help("Write dependency output to the specified file"),
        )
        .arg(
            Arg::new("dep_phony")
                .long("MP")
                .action(ArgAction::SetTrue)
                .help("Emit phony make targets for dependency headers"),
        )
        .arg(
            Arg::new("dep_target")
                .long("MT")
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Set a dependency target"),
        )
        .arg(
            Arg::new("dep_quoted_target")
                .long("MQ")
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Set a make-quoted dependency target"),
        )
        .arg(
            Arg::new("dump_macro_definitions")
                .long("dump-macro-definitions")
                .action(ArgAction::SetTrue)
                .help("Dump macro definitions while emitting preprocessed source"),
        )
        .arg(
            Arg::new("dump_macros")
                .long("dump-macros")
                .action(ArgAction::SetTrue)
                .help("Dump macro definitions after preprocessing"),
        )
        .arg(
            Arg::new("trace_includes")
                .long("trace-includes")
                .action(ArgAction::SetTrue)
                .help("Print include nesting while preprocessing"),
        )
        .arg(
            Arg::new("line_markers")
                .long("line-markers")
                .action(ArgAction::SetTrue)
                .conflicts_with("suppress_line_markers")
                .help("Emit preprocessor line markers in -E output"),
        )
        .arg(
            Arg::new("suppress_line_markers")
                .long("suppress-line-markers")
                .action(ArgAction::SetTrue)
                .help("Suppress preprocessor line markers"),
        )
        .arg(
            Arg::new("language")
                .short('x')
                .num_args(1)
                .help("Specify the source language for following inputs"),
        )
        .arg(
            Arg::new("output")
                .short('o')
                .num_args(1)
                .help("Write output to the specified file"),
        )
        .arg(
            Arg::new("target")
                .short('t')
                .long("target")
                .num_args(1)
                .value_parser(clap::builder::PossibleValuesParser::new(
                    Target::ALIASES.map(|(name, _)| name),
                ))
                .help("Choose target platform"),
        )
        .arg(
            Arg::new("cc")
                .long("cc")
                .num_args(1)
                .help("C compiler driver to use for preprocessing, assembly, and linking"),
        )
        .arg(
            Arg::new("sysroot")
                .long("sysroot")
                .num_args(1)
                .help("Pass a target sysroot to preprocessing and linking"),
        )
        .arg(
            Arg::new("isysroot")
                .long("isysroot")
                .num_args(1)
                .help("Pass an include sysroot to preprocessing"),
        )
        .arg(
            Arg::new("nostdlib")
                .long("nostdlib")
                .action(ArgAction::SetTrue)
                .help("Do not link standard startup files or libraries"),
        )
        .arg(
            Arg::new("nodefaultlibs")
                .long("nodefaultlibs")
                .action(ArgAction::SetTrue)
                .help("Do not link default system libraries"),
        )
        .arg(
            Arg::new("linker_arg")
                .long("linker-arg")
                .num_args(1)
                .allow_hyphen_values(true)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Pass an argument through to the linker driver"),
        )
        .arg(
            Arg::new("assembler_arg")
                .long("assembler-arg")
                .num_args(1)
                .allow_hyphen_values(true)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Pass an argument through to the assembler driver"),
        )
        .arg(
            Arg::new("xpreprocessor")
                .long("Xpreprocessor")
                .num_args(1)
                .allow_hyphen_values(true)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Pass an argument through to the external preprocessor"),
        )
        .arg(
            Arg::new("internal_cpp")
                .long("internal-cpp")
                .action(ArgAction::SetTrue)
                .help("Use rnqcc's internal preprocessor for self-contained sources and local includes"),
        )
        .arg(
            Arg::new("include_path")
                .short('I')
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Add an include search directory for preprocessing"),
        )
        .arg(
            Arg::new("macro_include")
                .long("imacros")
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Preprocess a header for macro definitions before each source file"),
        )
        .arg(
            Arg::new("forced_include")
                .long("include")
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Preprocess a header before each source file"),
        )
        .arg(
            Arg::new("iquote")
                .long("iquote")
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Add a quote-include-only search directory for preprocessing"),
        )
        .arg(
            Arg::new("isystem")
                .long("isystem")
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Add a system include search directory for preprocessing"),
        )
        .arg(
            Arg::new("idirafter")
                .long("idirafter")
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Add a late system include search directory for preprocessing"),
        )
        .arg(
            Arg::new("nostdinc")
                .long("nostdinc")
                .action(ArgAction::SetTrue)
                .help("Do not search standard system include directories"),
        )
        .arg(
            Arg::new("define")
                .short('D')
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Define a preprocessor macro"),
        )
        .arg(
            Arg::new("undefine")
                .short('U')
                .num_args(1)
                .action(ArgAction::Append)
                .num_args(1)
                .help("Undefine a preprocessor macro"),
        )
        .arg(
            Arg::new("print_targets")
                .long("print-targets")
                .action(ArgAction::SetTrue)
                .help("Print supported backend targets"),
        )
        .arg(
            Arg::new("native_elf")
                .long("native-elf")
                .action(ArgAction::SetTrue)
                .help("Write scalar Linux ELF objects directly without an assembler or LLVM (-c)"),
        )
        .arg(
            Arg::new("debug_info")
                .long("debug-info")
                .value_parser(clap::value_parser!(bool))
                .default_value("false")
                .help("Emit source-level debugging information (-g)"),
        )
        .arg(
            Arg::new("debug")
                .short('d')
                .long("debug")
                .action(ArgAction::SetTrue)
                .help("Write out debug information"),
        )
        .arg(
            Arg::new("dump_ast")
                .long("dump-ast")
                .action(ArgAction::SetTrue)
                .help("Print the resolved AST to stderr while continuing compilation"),
        )
        .arg(
            Arg::new("dump_tacky")
                .long("dump-tacky")
                .action(ArgAction::SetTrue)
                .help("Print optimized TACKY IR to stderr while continuing compilation"),
        )
        .arg(
            Arg::new("dump_tacky_pre_opt")
                .long("dump-tacky-pre-opt")
                .action(ArgAction::SetTrue)
                .help("Print TACKY IR before optimization to stderr while continuing compilation"),
        )
        .arg(
            Arg::new("dump_asm_ir")
                .long("dump-asm-ir")
                .action(ArgAction::SetTrue)
                .help("Print assembly IR to stderr while continuing compilation"),
        )
        .arg(
            Arg::new("source_comments")
                .long("source-comments")
                .action(ArgAction::SetTrue)
                .help("Annotate generated assembly with the preprocessed source path"),
        )
        .arg(
            Arg::new("wall")
                .long("Wall")
                .action(ArgAction::SetTrue)
                .help("Enable warning diagnostics"),
        )
        .arg(
            Arg::new("werror")
                .long("Werror")
                .action(ArgAction::SetTrue)
                .overrides_with_all(["werror", "wno_error"])
                .help("Treat enabled warning diagnostics as errors"),
        )
        .arg(
            Arg::new("wno_error")
                .long("Wno-error")
                .action(ArgAction::SetTrue)
                .overrides_with_all(["wno_error", "werror"])
                .help("Do not treat warnings as errors"),
        )
        .arg(
            Arg::new("wuninitialized")
                .long("Wuninitialized")
                .action(ArgAction::SetTrue)
                .overrides_with_all(["wuninitialized", "wno_uninitialized"])
                .help("Warn when a local scalar can be read before it is assigned"),
        )
        .arg(
            Arg::new("wno_uninitialized")
                .long("Wno-uninitialized")
                .action(ArgAction::SetTrue)
                .overrides_with_all(["wuninitialized", "wno_uninitialized"])
                .help("Disable warnings about uninitialized locals"),
        )
        .arg(
            Arg::new("wunreachable_code")
                .long("Wunreachable-code")
                .action(ArgAction::SetTrue)
                .help("Warn about statements that can never run (off by default, as in GCC and Clang)"),
        )
        .arg(
            Arg::new("wno_unreachable")
                .long("Wno-unreachable")
                .action(ArgAction::SetTrue)
                .help("Disable unreachable statement warnings"),
        )
        .arg(
            Arg::new("wno_missing_return")
                .long("Wno-missing-return")
                .action(ArgAction::SetTrue)
                .help("Disable missing return warnings"),
        )
        .arg(
            Arg::new("wcompare_distinct_pointer_types")
                .long("Wcompare-distinct-pointer-types")
                .action(ArgAction::SetTrue)
                .help("Enable distinct pointer comparison warnings"),
        )
        .arg(
            Arg::new("wno_compare_distinct_pointer_types")
                .long("Wno-compare-distinct-pointer-types")
                .action(ArgAction::SetTrue)
                .help("Disable distinct pointer comparison warnings"),
        )
        .arg(
            Arg::new("wdeprecated_declarations")
                .long("Wdeprecated-declarations")
                .action(ArgAction::SetTrue)
                .help("Enable deprecated declaration warnings"),
        )
        .arg(
            Arg::new("wno_deprecated_declarations")
                .long("Wno-deprecated-declarations")
                .action(ArgAction::SetTrue)
                .help("Disable deprecated declaration warnings"),
        )
        .arg(
            Arg::new("keep_temps")
                .long("keep-temps")
                .action(ArgAction::SetTrue)
                .help("Keep preprocessed and assembly intermediate files"),
        )
        .arg(
            Arg::new("fold_constants")
                .long("fold-constants")
                .action(ArgAction::SetTrue)
                .help("Enable constant folding optimization"),
        )
        .arg(
            Arg::new("eliminate_unreachable_code")
                .long("eliminate-unreachable-code")
                .action(ArgAction::SetTrue)
                .help("Enable unreachable code elimination"),
        )
        .arg(
            Arg::new("propagate_copies")
                .long("propagate-copies")
                .action(ArgAction::SetTrue)
                .help("Enable copy propagation"),
        )
        .arg(
            Arg::new("eliminate_dead_stores")
                .long("eliminate-dead-stores")
                .action(ArgAction::SetTrue)
                .help("Enable dead store elimination"),
        )
        .arg(
            Arg::new("licm")
                .long("licm")
                .action(ArgAction::SetTrue)
                .help("Enable loop-invariant code motion"),
        )
        .arg(
            Arg::new("cse")
                .long("cse")
                .action(ArgAction::SetTrue)
                .help("Enable common subexpression elimination"),
        )
        .arg(
            Arg::new("inline_functions")
                .long("inline-functions")
                .action(ArgAction::SetTrue)
                .help("Enable function inlining"),
        )
        .arg(
            Arg::new("ipcp")
                .long("ipcp")
                .action(ArgAction::SetTrue)
                .help("Enable interprocedural constant propagation"),
        )
        .arg(
            Arg::new("optimize")
                .long("optimize")
                .action(ArgAction::SetTrue)
                .help("Enable all optimizations"),
        )
        .arg(
            Arg::new("no_coalescing")
                .long("no-coalescing")
                .action(ArgAction::SetTrue)
                .help("Disable register coalescing"),
        )
        .arg(
            Arg::new("instrument_functions")
                .long("finstrument-functions")
                .action(ArgAction::SetTrue)
                .help("Emit __cyg_profile_func_enter/exit calls"),
        )
        .arg(
            Arg::new("permissive")
                .long("fpermissive")
                .action(ArgAction::SetTrue)
                .help("Permit selected GCC invalid-C compatibility cases"),
        )
        .arg(
            Arg::new("lto")
                .long("lto")
                .overrides_with("no_lto")
                .action(ArgAction::SetTrue)
                .help("Optimize across source files when linking"),
        )
        .arg(
            Arg::new("no_lto")
                .long("no-lto")
                .overrides_with("lto")
                .action(ArgAction::SetTrue)
                .help("Do not optimize across source files"),
        )
        .arg(
            Arg::new("lto_origin")
                .long("lto-origin")
                .num_args(1)
                .allow_hyphen_values(true)
                .action(ArgAction::Append)
                .hide(true),
        )
        .arg(
            Arg::new("lto_whole_program")
                .long("lto-whole-program")
                .action(ArgAction::SetTrue)
                .hide(true),
        )
        .arg(
            Arg::new("src_files")
                .index(1)
                .required_unless_present("print_targets")
                .action(ArgAction::Append)
                .help("Input file(s)"),
        )
        .get_matches_from(args);

    if matches.get_flag("print_targets") {
        for target in Target::SUPPORTED {
            println!("{}", target.triple_name());
        }
        return Ok(());
    }

    let dependency_mode_count = [
        "dep_only",
        "dep_user_only",
        "dep_side_effect",
        "dep_side_effect_user",
    ]
    .iter()
    .filter(|name| matches.get_flag(name))
    .count();
    if dependency_mode_count > 1 {
        return Err("-M, -MM, -MD, and -MMD are mutually exclusive".to_string());
    }
    if dependency_mode_count == 0
        && (matches.get_one::<String>("dep_file").is_some()
            || matches.get_flag("dep_phony")
            || matches.get_many::<String>("dep_target").is_some()
            || matches.get_many::<String>("dep_quoted_target").is_some())
    {
        return Err("-MF, -MP, -MT, and -MQ require -M, -MM, -MD, or -MMD".to_string());
    }

    let dependency_options = DependencyOptions {
        emit: matches.get_flag("dep_only") || matches.get_flag("dep_user_only"),
        side_effect: matches.get_flag("dep_side_effect")
            || matches.get_flag("dep_side_effect_user"),
        user_only: matches.get_flag("dep_user_only") || matches.get_flag("dep_side_effect_user"),
        phony_targets: matches.get_flag("dep_phony"),
        missing_headers_generated: matches.get_flag("dep_missing_generated"),
        file: matches
            .get_one::<String>("dep_file")
            .map(String::as_str)
            .map(str::to_string),
        targets: dependency_targets,
    };

    if dependency_options.missing_headers_generated && !dependency_options.emit {
        return Err("-MG requires -M or -MM".to_string());
    }

    let dump_macros = matches.get_flag("dump_macros") || matches.get_flag("dump_macro_definitions");
    let suppress_preprocessed_output =
        matches.get_flag("dump_macros") && !matches.get_flag("dump_macro_definitions");
    let stage = if matches.get_flag("preprocess_only") || dependency_options.emit || dump_macros {
        Stage::Preprocess
    } else if matches.get_flag("emit_asm") {
        Stage::Assembly
    } else if matches.get_flag("compile_only") {
        Stage::Object
    } else {
        matches
            .get_one::<String>("stage")
            .map(String::as_str)
            .and_then(Stage::parse)
            .unwrap_or(Stage::Executable)
    };
    // Like GCC and Clang, `-E` output carries `# line "file"` markers unless
    // -P is given (MicroPython's qstr scan splits on them).
    let warn_uninitialized = (matches.get_flag("wuninitialized") || matches.get_flag("wall"))
        && !matches.get_flag("wno_uninitialized");
    let default_line_markers = matches.get_flag("line_markers")
        || ((stage == Stage::Preprocess || matches.get_flag("debug_info") || warn_uninitialized)
            && !matches.get_flag("suppress_line_markers"));

    let target = match matches.get_one::<String>("target").map(String::as_str) {
        Some(target_name) => Target::parse(target_name)
            .ok_or_else(|| format!("unsupported target: {}", target_name))?,
        _ => current_target(),
    };

    let debug = matches.get_flag("debug");
    let keep_temps = matches.get_flag("keep_temps");
    let src_files: Vec<&str> = matches
        .get_many::<String>("src_files")
        .ok_or_else(|| "no input files".to_string())?
        .map(String::as_str)
        .collect();
    let output = matches.get_one::<String>("output").map(String::as_str);
    let language = matches.get_one::<String>("language").map(String::as_str);
    // `cc -c header.h -o header.h.gch` builds a GCC precompiled header. rnqcc
    // has no PCH format; leave no file behind so `-include header.h` falls
    // back to the header text (a stale non-PCH .gch would be rejected by the
    // external preprocessor).
    if stage == Stage::Object
        && output.is_some_and(|path| path.ends_with(".gch") || path.ends_with(".pch"))
        && src_files
            .iter()
            .all(|src| language == Some("c-header") || (language.is_none() && src.ends_with(".h")))
    {
        if let Some(path) = output {
            let _ = std::fs::remove_file(path);
        }
        return Ok(());
    }
    let sysroot = matches
        .get_one::<String>("sysroot")
        .map(String::as_str)
        .or_else(|| matches.get_one::<String>("isysroot").map(String::as_str));
    let cc = matches
        .get_one::<String>("cc")
        .map(String::as_str)
        .map(str::to_string)
        .or_else(|| {
            std::env::var("CC")
                .ok()
                .filter(|cc| !running_nested() && !cc_refers_to_self(cc))
        })
        .unwrap_or_else(|| DEFAULT_DRIVER.to_string());

    let all_opts = matches.get_flag("optimize");
    let mut opt_flags = optimize::OptimizationFlags::from_cli(
        all_opts,
        optimize::OptimizationFlagSelections {
            fold_constants: matches.get_flag("fold_constants"),
            eliminate_unreachable_code: matches.get_flag("eliminate_unreachable_code"),
            propagate_copies: matches.get_flag("propagate_copies"),
            eliminate_dead_stores: matches.get_flag("eliminate_dead_stores"),
            licm: matches.get_flag("licm"),
            eliminate_common_subexpressions: matches.get_flag("cse"),
            inline_functions: matches.get_flag("inline_functions"),
            interprocedural_constant_propagation: matches.get_flag("ipcp"),
        },
    );

    let no_coalescing = matches.get_flag("no_coalescing");
    let instrument_functions = matches.get_flag("instrument_functions");
    let internal_cpp = matches.get_flag("internal_cpp");
    let include_paths = IncludePaths {
        quote: matches
            .get_many::<String>("iquote")
            .map(|values| values.map(PathBuf::from).collect())
            .unwrap_or_default(),
        user: matches
            .get_many::<String>("include_path")
            .map(|values| values.map(PathBuf::from).collect())
            .unwrap_or_default(),
        system: matches
            .get_many::<String>("isystem")
            .map(|values| values.map(PathBuf::from).collect())
            .unwrap_or_default(),
        after: matches
            .get_many::<String>("idirafter")
            .map(|values| values.map(PathBuf::from).collect())
            .unwrap_or_default(),
        use_standard_system: !matches.get_flag("nostdinc"),
    };
    let macro_includes: Vec<PathBuf> = matches
        .get_many::<String>("macro_include")
        .map(|values| values.map(PathBuf::from).collect())
        .unwrap_or_default();
    let forced_includes: Vec<PathBuf> = matches
        .get_many::<String>("forced_include")
        .map(|values| values.map(PathBuf::from).collect())
        .unwrap_or_default();
    let cli_macros = ordered_cli_macros(&matches);
    let linker_args: Vec<OsString> = matches
        .get_many::<String>("linker_arg")
        .map(|values| values.map(OsString::from).collect())
        .unwrap_or_default();
    let assembler_args: Vec<OsString> = matches
        .get_many::<String>("assembler_arg")
        .map(|values| values.map(OsString::from).collect())
        .unwrap_or_default();
    let extra_preprocessor_args: Vec<OsString> = matches
        .get_many::<String>("xpreprocessor")
        .map(|values| values.map(OsString::from).collect())
        .unwrap_or_default();
    if let Some(flag) = extra_preprocessor_args
        .iter()
        .rev()
        .find(|a| *a == "-fschedule-insns2" || *a == "-fno-schedule-insns2")
    {
        opt_flags.schedule = all_opts && flag == "-fschedule-insns2";
    }
    if let Some(enabled) = vectorization_flag(&extra_preprocessor_args) {
        opt_flags.vectorize = all_opts && enabled;
    }
    let target = x86_width(
        target,
        extra_preprocessor_args.iter().filter_map(|a| a.to_str()),
    );
    let dumps = compile::DumpOptions {
        ast: matches.get_flag("dump_ast"),
        tacky_pre_opt: matches.get_flag("dump_tacky_pre_opt"),
        tacky: matches.get_flag("dump_tacky"),
        asm_ir: matches.get_flag("dump_asm_ir"),
        source_comments: matches.get_flag("source_comments"),
        debug_info: *matches.get_one::<bool>("debug_info").unwrap_or(&false),
    };
    let lto_origins: Vec<String> = matches
        .get_many::<String>("lto_origin")
        .map(|values| values.cloned().collect())
        .unwrap_or_default();
    let warnings = compile::WarningOptions {
        // The sources that a link joins have been checked before.
        enabled: lto_origins.is_empty(),
        // Like GCC and Clang, unreachable-code warnings are opt-in; -Werror
        // builds (MicroPython) otherwise fail on code after noreturn calls.
        unreachable: matches.get_flag("wunreachable_code") && !matches.get_flag("wno_unreachable"),
        missing_return: !matches.get_flag("wno_missing_return"),
        uninitialized: warn_uninitialized,
        compare_distinct_pointer_types: !matches.get_flag("wno_compare_distinct_pointer_types"),
        deprecated_declarations: !matches.get_flag("wno_deprecated_declarations"),
        error: matches.get_flag("werror"),
    };
    let permissive = matches.get_flag("permissive");
    let lto = matches.get_flag("lto");
    let native_elf = matches.get_flag("native_elf");
    let freestanding = extra_preprocessor_args
        .iter()
        .any(|arg| arg == "-ffreestanding" || arg == "-mcmodel=kernel");
    let lto_args =
        (lto && all_opts && !dumps.debug_info && !native_elf && !freestanding).then(|| {
            let mut args = vec![
                "--target".to_string(),
                target.triple_name().to_string(),
                "-O2".to_string(),
                "--cc".to_string(),
                cc.clone(),
            ];
            for (flag, name) in [
                (no_coalescing, "--no-coalescing"),
                (instrument_functions, "--finstrument-functions"),
                (permissive, "--fpermissive"),
            ] {
                if flag {
                    args.push(name.to_string());
                }
            }
            for (option, values) in [
                ("--Xpreprocessor", &extra_preprocessor_args),
                ("--assembler-arg", &assembler_args),
            ] {
                for value in values.iter().filter_map(|value| value.to_str()) {
                    if ["-f", "-m", "-std", "-W"]
                        .iter()
                        .any(|prefix| value.starts_with(prefix))
                        && (option == "--assembler-arg" || !value.starts_with("-W"))
                    {
                        args.extend([option.to_string(), value.to_string()]);
                    }
                }
            }
            args
        });

    driver(DriverOptions {
        lto,
        lto_args,
        lto_origins,
        lto_whole_program: matches.get_flag("lto_whole_program"),
        native_elf,
        target,
        debug,
        stage,
        sources: &src_files,
        language,
        output,
        opt_flags: &opt_flags,
        cc: &cc,
        no_coalescing,
        instrument_functions,
        permissive,
        keep_temps,
        internal_cpp,
        include_paths,
        macro_includes,
        forced_includes,
        cli_macros,
        dumps,
        warnings,
        dependency_options,
        dump_macros,
        suppress_preprocessed_output,
        trace_includes: matches.get_flag("trace_includes"),
        // Like GCC and Clang, `-E` output carries `# line "file"` markers
        // unless -P is given (MicroPython's qstr scan splits on them).
        line_markers: default_line_markers,
        sysroot,
        nostdlib: matches.get_flag("nostdlib"),
        nodefaultlibs: matches.get_flag("nodefaultlibs"),
        linker_args,
        assembler_args,
        extra_preprocessor_args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_optimization_level_wins() {
        let normalize = |args: &[&str]| {
            normalize_driver_args(args.iter().map(OsString::from))
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            normalize(&["-O2", "-O3", "file.c"]),
            [
                "--Xpreprocessor",
                "-O2",
                "--optimize",
                "--Xpreprocessor",
                "-O3",
                "file.c"
            ]
        );
        assert_eq!(
            normalize(&["--optimize", "-O0", "file.c"]),
            ["--Xpreprocessor", "-O2", "--Xpreprocessor", "-O0", "file.c"]
        );
        assert_eq!(
            normalize(&["-O0", "file.c", "-O2"]),
            [
                "--Xpreprocessor",
                "-O0",
                "file.c",
                "--optimize",
                "--Xpreprocessor",
                "-O2"
            ]
        );
        assert_eq!(
            normalize(&["-D", "-O2", "-O0"]),
            ["-D", "-O2", "--Xpreprocessor", "-O0"]
        );
        assert_eq!(
            normalize(&["-O2", "--", "-O0"]),
            ["--optimize", "--Xpreprocessor", "-O2", "--", "-O0"]
        );
    }

    #[test]
    fn drops_stray_empty_arguments_but_keeps_empty_option_values() {
        let normalized =
            normalize_driver_args(["-shared", "-o", "", "a.o", "", "-D", ""].map(OsString::from));
        assert_eq!(
            normalized,
            ["--linker-arg", "-shared", "-o", "", "a.o", "-D", ""]
                .map(OsString::from)
                .to_vec()
        );
    }

    #[test]
    fn normalizes_separate_driver_option_values() {
        let args = normalize_driver_args([
            OsString::from("-std"),
            OsString::from("c11"),
            OsString::from("-Xlinker"),
            OsString::from("-z"),
            OsString::from("-include"),
            OsString::from("config.h"),
            OsString::from("-L"),
            OsString::from("lib"),
            OsString::from("-l"),
            OsString::from("m"),
        ]);
        let args = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        assert_eq!(
            args,
            vec![
                "--Xpreprocessor",
                "-std=c11",
                "--linker-arg",
                "-Wl,-z",
                "--include",
                "config.h",
                "--linker-arg",
                "-Llib",
                "--linker-arg",
                "-lm",
            ]
        );
    }

    #[test]
    fn normalizes_cmake_arch_option() {
        let args = normalize_driver_args([OsString::from("-arch"), OsString::from("arm64")]);
        let args = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        assert_eq!(args, vec!["--target", "aarch64-macos"]);
    }

    #[test]
    fn accepts_cmake_verbose_driver_option() {
        assert!(normalize_driver_args([OsString::from("-v")]).is_empty());
    }

    #[test]
    fn preserves_glued_isysroot_path() {
        let args = normalize_driver_args([
            OsString::from("-isysroot/usr/local/sysroot"),
            OsString::from("-isysroot=/opt/sysroot"),
        ]);
        let args = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        assert_eq!(
            args,
            vec![
                "--isysroot",
                "/usr/local/sysroot",
                "--isysroot",
                "=/opt/sysroot",
            ]
        );
    }

    #[test]
    fn temporary_paths_are_unique_and_reserved() -> Result<(), String> {
        let first = temp_path_for("collision.c", 0, "i")?;
        let second = temp_path_for("collision.c", 0, "i")?;
        assert_ne!(first, second);
        assert!(Path::new(&first).is_file());
        assert!(Path::new(&second).is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&first)
                    .map_err(|err| err.to_string())?
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        std::fs::remove_file(first).map_err(|err| err.to_string())?;
        std::fs::remove_file(second).map_err(|err| err.to_string())?;
        Ok(())
    }

    #[test]
    fn text_output_replaces_contents_and_preserves_permissions() -> Result<(), String> {
        let path = temp_path_for("dependency", 0, "d")?;
        std::fs::write(&path, "old\n").map_err(|err| err.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640))
                .map_err(|err| err.to_string())?;
        }

        write_text_output(&path, "new\n")?;
        assert_eq!(
            std::fs::read_to_string(&path).map_err(|err| err.to_string())?,
            "new\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path)
                    .map_err(|err| err.to_string())?
                    .permissions()
                    .mode()
                    & 0o777,
                0o640
            );
        }
        std::fs::remove_file(path).map_err(|err| err.to_string())?;
        Ok(())
    }

    #[test]
    fn make_paths_quote_context_sensitive_characters() {
        assert_eq!(
            quote_make_word("dir/a*b?[header]%name.h"),
            "dir/a*b?[header]\\%name.h"
        );
        assert_eq!(
            quote_make_prerequisite("dir/a*b?[header]%name.h"),
            "dir/a*b?[header]%name.h"
        );
        assert_eq!(quote_make_prerequisite("dir/a\\b.h"), "dir/a\\b.h");
        assert_eq!(quote_make_prerequisite("dir/a\\ b.h"), "dir/a\\\\\\ b.h");
    }

    #[cfg(unix)]
    #[test]
    fn temporary_path_reservation_does_not_follow_symlinks() -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let first = temp_path_for("symlink.c", 0, "i")?;
        std::fs::remove_file(&first).map_err(|err| err.to_string())?;
        let sentinel = format!("{first}.sentinel");
        std::fs::write(&sentinel, "untouched").map_err(|err| err.to_string())?;
        symlink(&sentinel, &first).map_err(|err| err.to_string())?;

        let second = temp_path_for("symlink.c", 0, "i")?;
        assert_ne!(first, second);
        assert!(Path::new(&first).is_symlink());
        assert_eq!(
            std::fs::read_to_string(&sentinel).map_err(|err| err.to_string())?,
            "untouched"
        );

        std::fs::remove_file(first).map_err(|err| err.to_string())?;
        std::fs::remove_file(second).map_err(|err| err.to_string())?;
        std::fs::remove_file(sentinel).map_err(|err| err.to_string())?;
        Ok(())
    }
}
