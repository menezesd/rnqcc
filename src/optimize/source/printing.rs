use crate::types::{CType, Exp, FunctionDeclaration, StorageClass};
use std::collections::HashSet;

pub(super) fn compatible_target(fd: &FunctionDeclaration) -> bool {
    use CType::{Int, Pointer};
    !fd.variadic
        && fd.return_type == Int
        && fd.storage_class != Some(StorageClass::Static)
        && matches!(
            (fd.name.as_str(), fd.params.as_slice()),
            ("putchar", [(_, Int, _)])
                | ("puts", [(_, Pointer, _)])
                | ("fputc", [(_, Int, _), (_, Pointer, _)])
                | ("fputs", [(_, Pointer, _), (_, Pointer, _)])
        )
}

pub(super) fn discarded_call(exp: &Exp, targets: &HashSet<String>) -> Option<Exp> {
    let replacement = simplify(exp)?;
    match &replacement {
        Exp::FunctionCall(name, _) if !targets.contains(name) => None,
        _ => Some(replacement),
    }
}

// Only discard the return value at an expression statement. The checked
// variants must still handle arbitrary formats (especially %n) themselves.
fn simplify(exp: &Exp) -> Option<Exp> {
    let Exp::FunctionCall(name, args) = exp else {
        return None;
    };
    let (stream, va) = match name.as_str() {
        "__printf_chk" => (false, false),
        "__fprintf_chk" => (true, false),
        "__vprintf_chk" => (false, true),
        "__vfprintf_chk" => (true, true),
        _ => return None,
    };
    let (file, args) = if stream {
        let (file, args) = args.split_first()?;
        (Some(file), args)
    } else {
        (None, args.as_slice())
    };
    let [Exp::Constant(_), Exp::StringLiteral(fmt), rest @ ..] = args else {
        return None;
    };
    if fmt.contains('\0') {
        return None;
    }
    let mut newline = false;
    let text = match (fmt.as_str(), rest, va) {
        ("%c", [Exp::Constant(c)], false) => return Some(put_char(file, *c)),
        ("%s", [Exp::StringLiteral(s)], false) if !s.contains('\0') => s.as_str(),
        ("%s\n", [Exp::StringLiteral(s)], false) if !stream && !s.contains('\0') => {
            newline = true;
            s.as_str()
        }
        (s, [], false) | (s, [Exp::Var(_)], true) if !s.contains('%') => s,
        _ => return None,
    };
    if let Some(file) = file {
        return Some(Exp::FunctionCall(
            "fputs".into(),
            vec![Exp::StringLiteral(text.to_owned()), file.clone()],
        ));
    }
    if !newline {
        if text.is_empty() {
            return Some(Exp::Constant(0));
        }
        if text.len() == 1 && text.is_ascii() {
            return Some(put_char(None, text.as_bytes()[0].into()));
        }
    }
    let line = if newline {
        text
    } else {
        text.strip_suffix('\n')?
    };
    Some(Exp::FunctionCall(
        "puts".into(),
        vec![Exp::StringLiteral(line.to_owned())],
    ))
}

fn put_char(file: Option<&Exp>, c: i64) -> Exp {
    match file {
        Some(file) => Exp::FunctionCall("fputc".into(), vec![Exp::Constant(c), file.clone()]),
        None => Exp::FunctionCall("putchar".into(), vec![Exp::Constant(c)]),
    }
}
