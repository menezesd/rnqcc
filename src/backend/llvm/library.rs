//! LLVM 19+ C API boundary. Load lazily so the hand-written backends have
//! no run-time dependency on LLVM. All handles belong to this library.
use super::Machine;
use libloading::Library;
use std::{
    ffi::{c_char, c_int, c_void, CStr},
    ptr,
    sync::OnceLock,
};

type Handle = *mut c_void;
type Str = *const c_char;
type Message = *mut c_char;
type Dispose = unsafe extern "C" fn(Handle);
type Diagnostic = unsafe extern "C" fn(Handle, Handle);

// Resolve all entry points before allocating any LLVM resources. These
// signatures match llvm-c/{Core,IRReader,Analysis,TargetMachine,Error,
// Transforms/PassBuilder}.h. A missing symbol is a recoverable error.
macro_rules! api {
    ($($name:ident ($($arg:ty),*) $(-> $out:ty)?;)+) => {
        #[allow(non_snake_case)]
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $out)?,)+
            _library: Library,
        }
        impl Api {
            fn open(library: Library) -> Result<Self, String> {
                // SAFETY: The library is kept alive for the lifetime of the API.
                unsafe {
                    Ok(Self {
                        $($name: *library.get(concat!(stringify!($name), "\0").as_bytes())
                            .map_err(|err| err.to_string())?,)+
                        _library: library,
                    })
                }
            }
        }
    }
}
api! {
    LLVMContextCreate() -> Handle;
    LLVMContextDispose(Handle);
    LLVMContextSetDiagnosticHandler(Handle, Diagnostic, Handle);
    LLVMGetDiagInfoSeverity(Handle) -> c_int;
    LLVMGetDiagInfoDescription(Handle) -> Message;
    LLVMCreateMemoryBufferWithMemoryRangeCopy(Str, usize, Str) -> Handle;
    LLVMParseIRInContext(Handle, Handle, *mut Handle, *mut Message) -> c_int;
    LLVMVerifyModule(Handle, c_int, *mut Message) -> c_int;
    LLVMDisposeModule(Handle);
    LLVMDisposeMessage(Message);
    LLVMGetTargetFromTriple(Str, *mut Handle, *mut Message) -> c_int;
    LLVMCreateTargetMachineOptions() -> Handle;
    LLVMTargetMachineOptionsSetCPU(Handle, Str);
    LLVMTargetMachineOptionsSetFeatures(Handle, Str);
    LLVMTargetMachineOptionsSetABI(Handle, Str);
    LLVMTargetMachineOptionsSetCodeGenOptLevel(Handle, c_int);
    LLVMTargetMachineOptionsSetRelocMode(Handle, c_int);
    LLVMTargetMachineOptionsSetCodeModel(Handle, c_int);
    LLVMCreateTargetMachineWithOptions(Handle, Str, Handle) -> Handle;
    LLVMDisposeTargetMachineOptions(Handle);
    LLVMDisposeTargetMachine(Handle);
    LLVMCreateTargetDataLayout(Handle) -> Handle;
    LLVMSetModuleDataLayout(Handle, Handle);
    LLVMDisposeTargetData(Handle);
    LLVMCreatePassBuilderOptions() -> Handle;
    LLVMRunPasses(Handle, Str, Handle, Handle) -> Handle;
    LLVMDisposePassBuilderOptions(Handle);
    LLVMGetErrorMessage(Handle) -> Message;
    LLVMDisposeErrorMessage(Message);
    LLVMTargetMachineEmitToMemoryBuffer(Handle, Handle, c_int, *mut Message, *mut Handle) -> c_int;
    LLVMGetBufferStart(Handle) -> Str;
    LLVMGetBufferSize(Handle) -> usize;
    LLVMDisposeMemoryBuffer(Handle);
}

struct Owned(Handle, Dispose);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: Each non-null handle is paired with its API destructor
        // exactly once. Its parent context and library outlive it.
        unsafe { (self.1)(self.0) }
    }
}

fn load() -> Result<Api, String> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("RNQCC_LIBLLVM") {
        candidates.push(std::path::PathBuf::from(path));
    } else {
        for version in [19, 20, 21, 22, 23] {
            if cfg!(target_os = "macos") {
                candidates
                    .push(format!("/opt/local/libexec/llvm-{version}/lib/libLLVM.dylib").into());
                candidates
                    .push(format!("/opt/homebrew/opt/llvm@{version}/lib/libLLVM.dylib").into());
            } else {
                candidates.push(format!("libLLVM-{version}.so").into());
                candidates.push(format!("libLLVM.so.{version}.1").into());
            }
        }
        candidates.push(
            if cfg!(target_os = "macos") {
                "/opt/homebrew/opt/llvm/lib/libLLVM.dylib"
            } else {
                "libLLVM.so"
            }
            .into(),
        );
    }
    let mut reason = String::new();
    for path in candidates {
        // SAFETY: Use the system's shared LLVM library or the explicitly
        // configured compiler toolchain, never a path taken from a C file.
        let library = match unsafe { Library::new(&path) } {
            Ok(lib) => lib,
            Err(err) => {
                reason = err.to_string();
                continue;
            }
        };
        return Api::open(library);
    }
    Err(format!(
        "install shared LLVM 19+ or set RNQCC_LIBLLVM ({reason})"
    ))
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

struct Diagnostics<'a> {
    api: &'a Api,
    error: String,
}

unsafe extern "C" fn diagnose(info: Handle, data: Handle) {
    // SAFETY: Installed only on our local context. LLVM invokes the callback
    // synchronously and Diagnostics outlives the context.
    let d = unsafe { &mut *data.cast::<Diagnostics<'_>>() };
    if unsafe { (d.api.LLVMGetDiagInfoSeverity)(info) } == 0 {
        let message = unsafe { (d.api.LLVMGetDiagInfoDescription)(info) };
        d.error.push_str(&unsafe { d.api.message(message) });
        d.error.push('\n');
    }
}

impl Api {
    fn initialize(&self, family: &str) -> Result<(), String> {
        static INITIALIZED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let mut done = INITIALIZED.lock().map_err(|_| "initializing LLVM")?;
        if !done.iter().any(|name| name == family) {
            for part in [
                "TargetInfo",
                "Target",
                "TargetMC",
                "AsmPrinter",
                "AsmParser",
            ] {
                let name = format!("LLVMInitialize{family}{part}");
                // SAFETY: These are the no-argument, void initialization
                // routines exported by llvm-c/Target.h. Serialize registration.
                unsafe {
                    let init = self
                        ._library
                        .get::<unsafe extern "C" fn()>(name.as_bytes())
                        .map_err(|err| err.to_string())?;
                    init();
                }
            }
            done.push(family.into());
        }
        Ok(())
    }

    unsafe fn message(&self, message: Message) -> String {
        if message.is_null() {
            return "LLVM failed without a diagnostic".into();
        }
        // SAFETY: LLVM owns a terminated message transferred to the caller.
        let text = unsafe { CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.LLVMDisposeMessage)(message) };
        text
    }
}

pub(super) fn emit(
    machine: &Machine,
    ir: &str,
    object: bool,
    optimize: bool,
) -> Result<Vec<u8>, String> {
    let api = API.get_or_init(load).as_ref().map_err(Clone::clone)?;
    api.initialize(machine.family)?;
    let mut diagnostics = Diagnostics {
        api,
        error: String::new(),
    };
    let mut message = ptr::null_mut();
    let mut target = ptr::null_mut();
    let mut module = ptr::null_mut();
    let mut result = ptr::null_mut();
    // SAFETY: C strings have a trailing NUL. The input memory buffer is a
    // private copy consumed by LLVMParseIRInContext. A return status of zero
    // guarantees each out parameter is initialized. No borrowed LLVM data
    // escapes this scope, including the output bytes and diagnostic strings.
    unsafe {
        let context = Owned((api.LLVMContextCreate)(), api.LLVMContextDispose);
        (api.LLVMContextSetDiagnosticHandler)(
            context.0,
            diagnose,
            ptr::addr_of_mut!(diagnostics).cast(),
        );
        let buffer = (api.LLVMCreateMemoryBufferWithMemoryRangeCopy)(
            ir.as_ptr().cast(),
            ir.len(),
            c"rnqcc".as_ptr(),
        );
        if (api.LLVMParseIRInContext)(context.0, buffer, &mut module, &mut message) != 0 {
            return Err(api.message(message));
        }
        let module = Owned(module, api.LLVMDisposeModule);
        if (api.LLVMVerifyModule)(module.0, 2, &mut message) != 0 {
            return Err(api.message(message));
        }
        if !message.is_null() {
            (api.LLVMDisposeMessage)(message);
            message = ptr::null_mut();
        }
        let triple = machine.triple.as_ptr();
        if (api.LLVMGetTargetFromTriple)(triple, &mut target, &mut message) != 0 {
            return Err(api.message(message));
        }
        let opts = Owned(
            (api.LLVMCreateTargetMachineOptions)(),
            api.LLVMDisposeTargetMachineOptions,
        );
        (api.LLVMTargetMachineOptionsSetCPU)(opts.0, machine.cpu.as_ptr());
        (api.LLVMTargetMachineOptionsSetFeatures)(opts.0, machine.features.as_ptr());
        (api.LLVMTargetMachineOptionsSetABI)(opts.0, machine.abi.as_ptr());
        (api.LLVMTargetMachineOptionsSetCodeGenOptLevel)(opts.0, if optimize { 2 } else { 0 });
        (api.LLVMTargetMachineOptionsSetRelocMode)(opts.0, if machine.options.pic { 2 } else { 1 });
        if machine.family == "RISCV" {
            (api.LLVMTargetMachineOptionsSetCodeModel)(opts.0, 5); // medany
        }
        let tm = (api.LLVMCreateTargetMachineWithOptions)(target, triple, opts.0);
        if tm.is_null() {
            return Err("LLVM could not create target machine".to_string());
        }
        let tm = Owned(tm, api.LLVMDisposeTargetMachine);
        let layout = Owned(
            (api.LLVMCreateTargetDataLayout)(tm.0),
            api.LLVMDisposeTargetData,
        );
        (api.LLVMSetModuleDataLayout)(module.0, layout.0);
        if optimize {
            let options = Owned(
                (api.LLVMCreatePassBuilderOptions)(),
                api.LLVMDisposePassBuilderOptions,
            );
            let error = (api.LLVMRunPasses)(module.0, c"default<Os>".as_ptr(), tm.0, options.0);
            if !error.is_null() {
                let message = (api.LLVMGetErrorMessage)(error);
                let text = CStr::from_ptr(message).to_string_lossy().into_owned();
                (api.LLVMDisposeErrorMessage)(message);
                return Err(text);
            }
        }
        if (api.LLVMTargetMachineEmitToMemoryBuffer)(
            tm.0,
            module.0,
            object as c_int,
            &mut message,
            &mut result,
        ) != 0
        {
            return Err(api.message(message));
        }
        let result = Owned(result, api.LLVMDisposeMemoryBuffer);
        if !diagnostics.error.is_empty() {
            return Err(diagnostics.error);
        }
        let start = (api.LLVMGetBufferStart)(result.0);
        let size = (api.LLVMGetBufferSize)(result.0);
        Ok(std::slice::from_raw_parts(start.cast(), size).to_vec())
    }
}
