//! Link-time optimization (`-flto`).
//!
//! An object file built with `-flto` is an ordinary object that also holds
//! its preprocessed source, in a section that the linker leaves out. Linking
//! with `-flto` compiles the sources of all such objects again as one, and
//! links the result in their place. If that fails, the objects are linked as
//! they are.

use super::*;
use std::hash::Hasher;

/// Precedes the source in an object. The parts keep the whole from appearing
/// in this program.
fn magic() -> Vec<u8> {
    [b"\0rnqcc-lto".as_slice(), b"-unit-1\0"].concat()
}

/// A source file that can be compiled again.
#[derive(Clone)]
pub struct Unit {
    /// Options that it must be compiled with.
    pub args: Vec<String>,
    pub origin: String,
    pub source: String,
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u64).to_le_bytes());
    out.extend(bytes);
}

fn take(input: &mut &[u8]) -> Option<String> {
    let (length, rest) = input.split_first_chunk::<8>()?;
    let length = usize::try_from(u64::from_le_bytes(*length)).ok()?;
    let (bytes, rest) = rest.split_at_checked(length)?;
    *input = rest;
    String::from_utf8(bytes.to_vec()).ok()
}

/// Identifies the object that a unit was stored in. Without this, a tool that
/// joins or edits objects would have its work undone.
fn object_hash(object: &[u8], hash_at: usize) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(&object[..hash_at]);
    hasher.write(&object[hash_at + 8..]);
    hasher.finish()
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window[0] == needle[0] && window == needle)
        .map(|at| at + from)
}

impl Unit {
    /// Adds the unit to an assembly file. The returned file must exist until
    /// this has been assembled; then call `seal`.
    pub fn append_to(
        &self,
        assembly: &str,
        target: &Target,
    ) -> Result<rnqcc::tempfile::TempFile, String> {
        let mut payload = magic();
        payload.extend([0; 8]);
        put(&mut payload, self.origin.as_bytes());
        put(&mut payload, self.source.as_bytes());
        put(&mut payload, self.args.join("\0").as_bytes());
        let path = temp_path_for("lto", 0, "bin")?;
        let guard = rnqcc::tempfile::TempFile::new(path.clone());
        std::fs::write(&path, payload).map_err(|err| format!("could not write {path}: {err}"))?;
        let section = match target.os {
            TargetOs::MacOs => "__RNQCC,__lto,regular,debug",
            TargetOs::Linux => ".rnqcc.lto,\"e\",@progbits",
        };
        let quoted = path.replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::OpenOptions::new()
            .append(true)
            .open(assembly)
            .and_then(|mut file| write!(file, "\t.section {section}\n\t.incbin \"{quoted}\"\n"))
            .map_err(|err| format!("could not write {assembly}: {err}"))?;
        Ok(guard)
    }

    /// Reads the unit of an unchanged object file.
    fn from_object(path: &str) -> Option<Self> {
        let object = std::fs::read(path).ok()?;
        let magic = magic();
        let hash_at = find(&object, &magic, 0)? + magic.len();
        let (hash, mut rest) = object.get(hash_at..)?.split_first_chunk::<8>()?;
        if u64::from_le_bytes(*hash) != object_hash(&object, hash_at) {
            return None;
        }
        let origin = take(&mut rest)?;
        let source = take(&mut rest)?;
        let args = take(&mut rest)?.split('\0').map(str::to_string).collect();
        Some(Self {
            args,
            origin,
            source,
        })
    }
}

/// Marks an object as the one that its unit belongs to.
pub fn seal(path: &str) -> Result<(), String> {
    let failed = |err: std::io::Error| format!("could not update {path}: {err}");
    let mut object = std::fs::read(path).map_err(failed)?;
    let magic = magic();
    let Some(at) = find(&object, &magic, 0) else {
        return Ok(());
    };
    let hash_at = at + magic.len();
    if object.len() < hash_at + 8 {
        return Ok(());
    }
    let hash = object_hash(&object, hash_at);
    object[hash_at..hash_at + 8].copy_from_slice(&hash.to_le_bytes());
    std::fs::write(path, object).map_err(failed)
}

/// Whether the link can only use the program's symbols by way of `inputs`.
fn is_closed(target: &Target, linker_args: &[OsString]) -> bool {
    // ELF executables also provide symbols to the shared libraries they use.
    if target.os != TargetOs::MacOs {
        return false;
    }
    let mut directories = vec![PathBuf::from("/usr/local/lib")];
    let mut libraries = Vec::new();
    for arg in linker_args {
        let Some(arg) = arg.to_str() else {
            return false;
        };
        if let Some(directory) = arg.strip_prefix("-L") {
            directories.push(directory.into());
        } else if let Some(name) = arg.strip_prefix("-l") {
            libraries.push(name);
        } else if [
            "-shared",
            "-dynamiclib",
            "-bundle",
            "-rdynamic",
            "-r",
            "-static",
            "-u",
        ]
        .contains(&arg)
            || arg.contains("export")
            || arg.contains("-dylib")
            || arg.contains("-Wl,-r")
            || arg.contains("-Wl,-u")
            || arg.contains("-Wl,-e")
            || arg.contains("-Wl,-alias")
            || arg.contains("-Wl,-init")
            || arg.contains("-Wl,-order_file")
            || arg.contains("_load")
            || arg.contains("interposable")
            || arg.contains("flat_namespace")
            || arg.ends_with(".a")
            || arg.ends_with(".o")
        {
            return false;
        }
    }
    // Members of an archive may call back.
    !libraries.iter().any(|name| {
        directories.iter().any(|directory| {
            directory.join(format!("lib{name}.a")).exists()
                && !["dylib", "tbd"]
                    .iter()
                    .any(|ext| directory.join(format!("lib{name}.{ext}")).exists())
        })
    })
}

/// Compiles `units` to one object file.
fn compile(units: &[&Unit], whole_program: bool) -> Result<DriverArtifact, String> {
    let output = temp_path_for("lto", 0, "o")?;
    let guard = rnqcc::tempfile::TempFile::new(output.clone());
    let mut args = vec!["rnqcc".to_string()];
    args.extend(units[0].args.iter().cloned());
    if whole_program {
        args.push("--lto-whole-program".into());
    }
    let mut sources = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        let path = temp_path_for("lto", index, "i")?;
        sources.push(rnqcc::tempfile::TempFile::new(path.clone()));
        std::fs::write(&path, &unit.source)
            .map_err(|err| format!("could not write {path}: {err}"))?;
        args.extend(["--lto-origin".into(), unit.origin.clone(), path]);
    }
    args.extend(["-c".into(), "-o".into(), output.clone()]);
    let args = args.into_iter().map(OsString::from).collect();
    // Layout settings belong to a thread, and a crash must not end the link.
    std::thread::Builder::new()
        .name("rnqcc-lto".to_string())
        .stack_size(crate::DRIVER_STACK_SIZE)
        .spawn(move || compile_args(args))
        .map_err(|err| format!("could not start a thread: {err}"))?
        .join()
        .map_err(|_| "the compiler crashed".to_string())??;
    std::mem::forget(guard);
    Ok(DriverArtifact {
        src: "lto".to_string(),
        path: output,
        generated: true,
        unit: None,
    })
}

/// The inputs of a link after joining what can be joined. Returns nothing if
/// they are better linked as they are.
pub fn join(
    inputs: &[DriverArtifact],
    target: &Target,
    linker_args: &[OsString],
) -> Option<Vec<DriverArtifact>> {
    let units: Vec<Option<Unit>> = inputs
        .iter()
        .map(|input| {
            input.unit.clone().or_else(|| {
                (extension(&input.path) == "o" && !input.generated)
                    .then(|| Unit::from_object(&input.path))?
            })
        })
        .collect();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        let Some(unit) = unit else { continue };
        let same = |group: &&mut Vec<usize>| {
            units[group[0]]
                .as_ref()
                .is_some_and(|first| first.args == unit.args)
        };
        match groups.iter_mut().find(same) {
            Some(group) => group.push(index),
            None => groups.push(vec![index]),
        }
    }
    let whole_program =
        groups.len() == 1 && groups[0].len() == inputs.len() && is_closed(target, linker_args);
    let mut replaced: Vec<Option<DriverArtifact>> = inputs.iter().map(|_| None).collect();
    let mut dropped = vec![false; inputs.len()];
    let mut joined = false;
    for group in groups {
        if group.len() == 1 && !whole_program {
            continue;
        }
        let members: Vec<&Unit> = group.iter().filter_map(|&i| units[i].as_ref()).collect();
        match compile(&members, whole_program) {
            Ok(object) => {
                joined = true;
                replaced[group[0]] = Some(object);
                group.iter().for_each(|&index| dropped[index] = true);
            }
            Err(reason) => {
                let reason = reason.lines().next().unwrap_or_default().to_string();
                eprintln!("rnqcc: note: linking without link-time optimization: {reason}");
            }
        }
    }
    joined.then(|| {
        let mut result = Vec::new();
        for ((input, object), dropped) in inputs.iter().zip(replaced).zip(dropped) {
            match object {
                Some(object) => result.push(object),
                None if dropped => {}
                None => result.push(DriverArtifact {
                    src: input.src.clone(),
                    path: input.path.clone(),
                    generated: false,
                    unit: None,
                }),
            }
        }
        result
    })
}
