use std::collections::HashMap;

use super::lexer::{is_ident_continue, is_ident_start, lex};
use super::token::{PpToken, PpTokenKind};

const MAX_MACRO_EXPANSION_DEPTH: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroDef {
    Object(Vec<PpToken>),
    Function {
        params: Vec<String>,
        variadic: bool,
        body: Vec<PpToken>,
    },
}

pub type MacroTable = HashMap<String, MacroDef>;

pub trait MacroExpansionHooks {
    fn expand_unknown_ident(
        &mut self,
        _token: &PpToken,
        _name: &str,
    ) -> Result<Option<Vec<PpToken>>, String> {
        Ok(None)
    }

    /// Whether this is the condition of an `#if`, where the operand of
    /// `defined` is not expanded, not even if a macro produced it.
    fn is_condition(&self) -> bool {
        false
    }

    /// Evaluate a feature-probe operator (`__has_attribute(x)`, ...) that
    /// appears outside `#if`; Clang expands these wherever they occur.
    /// Returns the replacement and the index just past the operator's `)`.
    fn expand_probe_operator(
        &mut self,
        _tokens: &[PpToken],
        _index: usize,
    ) -> Result<Option<(Vec<PpToken>, usize)>, String> {
        Ok(None)
    }
}

/// Probe operators Clang evaluates during ordinary macro expansion.
pub fn is_expression_probe_operator(name: &str) -> bool {
    matches!(
        name,
        "__has_attribute"
            | "__has_builtin"
            | "__has_feature"
            | "__has_extension"
            | "__has_c_attribute"
            | "__has_declspec_attribute"
            | "__has_warning"
            | "__is_identifier"
    )
}

struct NoMacroExpansionHooks;

impl MacroExpansionHooks for NoMacroExpansionHooks {}

struct InvocationArgs {
    args: Vec<Vec<PpToken>>,
    next_index: usize,
}

struct BalancedTokens {
    tokens: Vec<PpToken>,
    next_index: usize,
}

#[derive(Default)]
struct MacroExpansionStats {
    enabled: bool,
    progress_interval: usize,
    next_progress: usize,
    calls: usize,
    input_tokens: usize,
    output_tokens: usize,
    object_expansions: usize,
    function_expansions: usize,
    hook_expansions: usize,
    max_disabled_depth: usize,
    by_name: HashMap<String, usize>,
}

impl MacroExpansionStats {
    fn new(enabled: bool) -> Self {
        let progress_interval = std::env::var("RNQCC_INTERNAL_CPP_STATS_EVERY")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        Self {
            enabled,
            progress_interval,
            next_progress: progress_interval,
            ..Self::default()
        }
    }

    fn record_call(&mut self, tokens: &[PpToken], disabled_depth: usize) {
        if !self.enabled {
            return;
        }
        self.calls = self.calls.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(tokens.len());
        self.max_disabled_depth = self.max_disabled_depth.max(disabled_depth);
    }

    fn record_output(&mut self, tokens: &[PpToken]) {
        if !self.enabled {
            return;
        }
        self.output_tokens = self.output_tokens.saturating_add(tokens.len());
    }

    fn record_object_macro(&mut self, name: &str) {
        if !self.enabled {
            return;
        }
        self.object_expansions = self.object_expansions.saturating_add(1);
        self.record_macro(name);
    }

    fn record_function_macro(&mut self, name: &str) {
        if !self.enabled {
            return;
        }
        self.function_expansions = self.function_expansions.saturating_add(1);
        self.record_macro(name);
    }

    fn record_hook_expansion(&mut self, name: &str) {
        if !self.enabled {
            return;
        }
        self.hook_expansions = self.hook_expansions.saturating_add(1);
        self.record_macro(name);
    }

    fn record_macro(&mut self, name: &str) {
        if !self.enabled {
            return;
        }
        let count = self.by_name.entry(name.to_string()).or_insert(0);
        *count = count.saturating_add(1);
        self.maybe_report_progress();
    }

    fn expansion_count(&self) -> usize {
        self.object_expansions
            .saturating_add(self.function_expansions)
            .saturating_add(self.hook_expansions)
    }

    fn maybe_report_progress(&mut self) {
        if self.progress_interval == 0 {
            return;
        }
        let expansions = self.expansion_count();
        if expansions < self.next_progress {
            return;
        }
        self.report_with_prefix("progress");
        while self.next_progress <= expansions {
            let Some(next_progress) = self.next_progress.checked_add(self.progress_interval) else {
                self.next_progress = usize::MAX;
                break;
            };
            self.next_progress = next_progress;
        }
    }

    fn report(&self) {
        if !self.enabled || self.expansion_count() == 0 {
            return;
        }
        self.report_with_prefix("final");
    }

    fn report_with_prefix(&self, prefix: &str) {
        let mut by_name: Vec<_> = self.by_name.iter().collect();
        by_name.sort_by(|(left_name, left_count), (right_name, right_count)| {
            right_count
                .cmp(left_count)
                .then_with(|| left_name.cmp(right_name))
        });
        eprintln!(
            "rnqcc internal-cpp macro stats ({prefix}): calls={} input_tokens={} output_tokens={} object_expansions={} function_expansions={} hook_expansions={} max_disabled_depth={}",
            self.calls,
            self.input_tokens,
            self.output_tokens,
            self.object_expansions,
            self.function_expansions,
            self.hook_expansions,
            self.max_disabled_depth
        );
        for (name, count) in by_name.into_iter().take(12) {
            eprintln!("rnqcc internal-cpp macro stats ({prefix}): macro {name} expanded {count}");
        }
    }
}

pub fn expand_macros(tokens: &[PpToken], macros: &MacroTable) -> Result<Vec<PpToken>, String> {
    expand_macros_with_hooks(tokens, macros, &mut NoMacroExpansionHooks)
}

pub fn expand_macros_with_hooks(
    tokens: &[PpToken],
    macros: &MacroTable,
    hooks: &mut dyn MacroExpansionHooks,
) -> Result<Vec<PpToken>, String> {
    let stats_enabled = std::env::var_os("RNQCC_INTERNAL_CPP_STATS").is_some();
    let mut stats = MacroExpansionStats::new(stats_enabled);
    let expanded = expand_macros_inner(tokens, macros, hooks, &mut Vec::new(), &mut stats, 0)?;
    if stats_enabled {
        stats.report();
    }
    Ok(expanded)
}

fn expand_macros_inner(
    tokens: &[PpToken],
    macros: &MacroTable,
    hooks: &mut dyn MacroExpansionHooks,
    disabled: &mut Vec<String>,
    stats: &mut MacroExpansionStats,
    depth: usize,
) -> Result<Vec<PpToken>, String> {
    // The replacement list and its caller's remaining tokens form one
    // stream. When a call starts in a replacement but consumes a closing
    // parenthesis in its caller, that replacement is no longer active.
    // In particular CAT(F, 1)(x) may call CAT again inside F1.
    let mut frames = vec![Frame {
        tokens: std::borrow::Cow::Borrowed(tokens),
        pos: 0,
    }];
    let mut out = Vec::new();
    stats.record_call(tokens, disabled.len());
    while let Some((frame, enclosing)) = frames.split_last_mut() {
        let index = frame.pos;
        frame.pos += 1;
        let Some(token) = frame.tokens.get(index) else {
            frames.pop();
            if !frames.is_empty() {
                disabled.pop();
            }
            continue;
        };
        let PpTokenKind::Ident(name) = &token.kind else {
            out.push(token.clone());
            continue;
        };
        if token.no_expand || disabled.iter().any(|n| n == name) {
            let mut unavailable = token.clone();
            unavailable.no_expand = true;
            out.push(unavailable);
            continue;
        }
        let Some((name, definition)) = macros.get_key_value(name) else {
            if name == "defined" && hooks.is_condition() {
                if let Ok(Some(parsed)) =
                    super::predicate::parse_predicate_operand(&frame.tokens, index)
                {
                    out.extend(frame.tokens[index..parsed.next_index].iter().cloned());
                    frame.pos = parsed.next_index;
                    continue;
                }
            }
            if is_expression_probe_operator(name) {
                if let Some((replacement, next)) =
                    hooks.expand_probe_operator(&frame.tokens, index)?
                {
                    stats.record_hook_expansion(name);
                    out.extend(replacement);
                    frame.pos = next;
                    continue;
                }
            }
            if let Some(replacement) = hooks.expand_unknown_ident(token, name)? {
                stats.record_hook_expansion(name);
                check_depth(depth + frames.len())?;
                out.extend(expand_macros_inner(
                    &replacement,
                    macros,
                    hooks,
                    disabled,
                    stats,
                    depth + frames.len(),
                )?);
            } else {
                out.push(token.clone());
            }
            continue;
        };
        let span = token.span;
        let mut replacement = match definition {
            MacroDef::Object(body) => {
                stats.record_object_macro(name);
                paste_tokens(body, macros)?
            }
            MacroDef::Function {
                params,
                variadic,
                body,
            } => {
                let following = frame.tokens[frame.pos..]
                    .iter()
                    .chain(enclosing.iter().rev().flat_map(|f| &f.tokens[f.pos..]));
                let Some(invocation) = parse_invocation_args(following)? else {
                    out.push(token.clone());
                    continue;
                };
                let args = if invocation.args.is_empty() && params.len() == 1 {
                    vec![Vec::new()]
                } else {
                    invocation.args
                };
                if (!variadic && args.len() != params.len()) || args.len() < params.len() {
                    out.push(token.clone());
                    continue;
                }
                consume(&mut frames, disabled, invocation.next_index);
                stats.record_function_macro(name);
                check_depth(depth + frames.len())?;
                substitute_function_macro(
                    body,
                    params,
                    *variadic,
                    &args,
                    macros,
                    hooks,
                    disabled,
                    stats,
                    depth + frames.len() - 1,
                )?
            }
        };
        if !replacement.is_empty() {
            check_depth(depth + frames.len())?;
            // Actual arguments were prescanned at their own locations.
            // Builtins in the replacement refer to the invocation site.
            for t in &mut replacement {
                t.span = span;
            }
            disabled.push(name.clone());
            stats.record_call(&replacement, disabled.len());
            frames.push(Frame {
                tokens: std::borrow::Cow::Owned(replacement),
                pos: 0,
            });
        }
    }
    stats.record_output(&out);
    Ok(out)
}

fn check_depth(depth: usize) -> Result<(), String> {
    if depth >= MAX_MACRO_EXPANSION_DEPTH {
        return Err(format!(
            "macro expansion nested too deeply (limit {})",
            MAX_MACRO_EXPANSION_DEPTH
        ));
    }
    Ok(())
}

struct Frame<'a> {
    tokens: std::borrow::Cow<'a, [PpToken]>,
    pos: usize,
}

/// Consume exactly the parsed argument list. Keep the frame containing the
/// closing parenthesis until its nested invocation has finished.
fn consume(frames: &mut Vec<Frame<'_>>, disabled: &mut Vec<String>, mut count: usize) {
    while let Some(top) = frames.last_mut() {
        let available = top.tokens.len() - top.pos;
        if count <= available {
            top.pos += count;
            return;
        }
        count -= available;
        frames.pop();
        disabled.pop();
    }
}

fn parse_invocation_args<'a>(
    tokens: impl Iterator<Item = &'a PpToken>,
) -> Result<Option<InvocationArgs>, String> {
    let mut tokens = tokens.enumerate();
    let first = tokens
        .find(|(_, t)| !matches!(t.kind, PpTokenKind::Newline(_) | PpTokenKind::Whitespace(_)));
    if !is_punct(first.map(|(_, t)| t), "(") {
        return Ok(None);
    }
    let mut args = Vec::new();
    let mut current = Vec::new();
    let mut depth = 0;
    for (index, token) in tokens {
        if is_punct(Some(token), "(") {
            depth += 1;
        } else if is_punct(Some(token), ")") {
            if depth == 0 {
                if !current.is_empty() || !args.is_empty() {
                    args.push(trim_tokens(&current));
                }
                return Ok(Some(InvocationArgs {
                    args,
                    next_index: index + 1,
                }));
            }
            depth -= 1;
        } else if depth == 0 && is_punct(Some(token), ",") {
            args.push(trim_tokens(&current));
            current.clear();
            continue;
        }
        current.push(token.clone());
    }
    Err("missing ')' in function-like macro invocation".to_string())
}

#[allow(clippy::too_many_arguments)]
fn substitute_function_macro(
    body: &[PpToken],
    params: &[String],
    variadic: bool,
    args: &[Vec<PpToken>],
    macros: &MacroTable,
    hooks: &mut dyn MacroExpansionHooks,
    disabled: &[String],
    stats: &mut MacroExpansionStats,
    depth: usize,
) -> Result<Vec<PpToken>, String> {
    // Arguments are prescanned with the macros currently being expanded still
    // disabled: tokens that came from an enclosing replacement list must not
    // re-expand that macro (`#define v G(v)` with `#define G(x) x`).
    let fixed_args = &args[..params.len()];
    let variadic_args = if variadic {
        &args[params.len()..]
    } else {
        &[][..]
    };
    let variadic_args_missing = variadic && args.len() == params.len();
    let joined_variadic_args = if variadic {
        join_variadic_args(variadic_args)
    } else {
        Vec::new()
    };
    // Prescan each argument at most once, and only when expansion is
    // requested. Raw arguments next to # or ## and unused arguments must
    // not advance __COUNTER__. Reuse the same tokens in nested wrappers.
    let mut prescanned = vec![None; params.len() + usize::from(variadic)];
    let mut expand_arg = |index: usize| -> Result<Vec<PpToken>, String> {
        expand_macros_inner(
            macro_arg(index, fixed_args, &joined_variadic_args),
            macros,
            hooks,
            &mut disabled.to_vec(),
            stats,
            depth + 1,
        )
    };
    let mut expanded = |index: usize, output: &mut Vec<PpToken>| -> Result<(), String> {
        let cached = &mut prescanned[index];
        if cached.is_none() {
            *cached = Some(expand_arg(index)?);
        }
        output.extend_from_slice(cached.as_deref().unwrap());
        Ok(())
    };
    let mut va_opt = false;
    if variadic && body.iter().any(|t| is_ident(Some(t), "__VA_OPT__")) {
        let mut tokens = Vec::new();
        expanded(params.len(), &mut tokens)?;
        va_opt = skip_ws(&tokens, 0) != tokens.len();
    }
    let body = process_va_opt_tokens(body, va_opt);
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < body.len() {
        if let Some(arg_index) = comma_va_args_paste(&body, index, params, variadic) {
            if !variadic_args_missing {
                out.push(body[index].clone());
                expanded(params.len(), &mut out)?;
            }
            index = arg_index + 1;
            continue;
        }
        if is_punct(body.get(index), "#") {
            let ident_index = skip_ws(&body, index + 1);
            if let Some(param_index) = param_index_at(&body, ident_index, params, variadic) {
                out.push(stringify_arg(
                    &body[index],
                    macro_arg(param_index, fixed_args, &joined_variadic_args),
                ));
                index = ident_index + 1;
                continue;
            }
        }
        if let Some(param_index) = param_index_at(&body, index, params, variadic) {
            let macro_arg = macro_arg(param_index, fixed_args, &joined_variadic_args);
            if adjacent_to_paste(&body, index) {
                if macro_arg.is_empty() {
                    while matches!(
                        out.last().map(|token| &token.kind),
                        Some(PpTokenKind::Whitespace(_))
                    ) {
                        out.pop();
                    }
                    if is_punct(out.last(), "##") {
                        out.pop();
                        while matches!(
                            out.last().map(|token| &token.kind),
                            Some(PpTokenKind::Whitespace(_))
                        ) {
                            out.pop();
                        }
                    } else {
                        let next = skip_ws(&body, index + 1);
                        if is_punct(body.get(next), "##") {
                            index = skip_ws(&body, next + 1);
                            continue;
                        }
                    }
                    index += 1;
                    continue;
                }
                out.extend_from_slice(macro_arg);
            } else {
                expanded(param_index, &mut out)?;
            }
            index += 1;
        } else {
            out.push(body[index].clone());
            index += 1;
        }
    }
    paste_tokens(&out, macros)
}

fn process_va_opt_tokens(body: &[PpToken], has_variadic_args: bool) -> Vec<PpToken> {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < body.len() {
        if is_ident(body.get(index), "__VA_OPT__") {
            let open = skip_ws(body, index + 1);
            if is_punct(body.get(open), "(") {
                if let Some(balanced) = collect_balanced(body, open) {
                    if has_variadic_args {
                        out.extend(balanced.tokens);
                    }
                    index = balanced.next_index;
                    continue;
                }
            }
        }
        out.push(body[index].clone());
        index += 1;
    }
    out
}

fn collect_balanced(tokens: &[PpToken], open_index: usize) -> Option<BalancedTokens> {
    let mut depth = 0usize;
    let mut out = Vec::new();
    for (index, token) in tokens.iter().enumerate().skip(open_index + 1) {
        if is_punct(Some(token), "(") {
            depth += 1;
            out.push(token.clone());
        } else if is_punct(Some(token), ")") {
            if depth == 0 {
                return Some(BalancedTokens {
                    tokens: out,
                    next_index: index + 1,
                });
            }
            depth -= 1;
            out.push(token.clone());
        } else {
            out.push(token.clone());
        }
    }
    None
}

fn paste_tokens(tokens: &[PpToken], macros: &MacroTable) -> Result<Vec<PpToken>, String> {
    let mut out: Vec<PpToken> = Vec::with_capacity(tokens.len());
    let mut index = 0usize;
    while index < tokens.len() {
        if is_punct(tokens.get(index), "##") {
            while matches!(
                out.last().map(|token| &token.kind),
                Some(PpTokenKind::Whitespace(_))
            ) {
                out.pop();
            }
            let Some(left) = out.pop() else {
                index += 1;
                continue;
            };
            let right_index = skip_ws(tokens, index + 1);
            let Some(right) = tokens.get(right_index) else {
                out.push(left);
                break;
            };
            let pasted_len = left.text().len().saturating_add(right.text().len());
            let mut pasted = String::with_capacity(pasted_len);
            pasted.push_str(left.text());
            pasted.push_str(right.text());
            // Assembly and linker scripts paste pieces such as the
            // ".init" suffix of a section name and GAS macro escapes.
            // Preserve their exact spelling when no single C token exists.
            out.push(match lex_pasted_token(&left, &pasted) {
                Ok(token) => token,
                Err(_) if macros.contains_key("__ASSEMBLER__") => {
                    left.clone_with_text(PpTokenKind::Punct(pasted))
                }
                Err(error) => return Err(error),
            });
            index = right_index + 1;
        } else {
            out.push(tokens[index].clone());
            index += 1;
        }
    }
    Ok(out)
}

fn lex_pasted_token(anchor: &PpToken, pasted: &str) -> Result<PpToken, String> {
    if pasted.starts_with(is_ident_start) && pasted.chars().all(is_ident_continue) {
        return Ok(anchor.clone_with_text(PpTokenKind::Ident(pasted.to_string())));
    }
    if is_pp_number(pasted) {
        return Ok(anchor.clone_with_text(PpTokenKind::Number(pasted.to_string())));
    }

    let pasted_tokens = lex(pasted)?;
    if pasted_tokens.len() != 1 || pasted_tokens[0].text() != pasted {
        return Err(format!("invalid token paste: {}", pasted));
    }
    Ok(pasted_tokens[0].clone())
}

fn is_pp_number(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first == '.' {
        matches!(chars.next(), Some(ch) if ch.is_ascii_digit()) && chars.all(is_pp_number_continue)
    } else {
        first.is_ascii_digit() && chars.all(is_pp_number_continue)
    }
}

fn is_pp_number_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '\'')
}

fn comma_va_args_paste(
    tokens: &[PpToken],
    index: usize,
    params: &[String],
    variadic: bool,
) -> Option<usize> {
    if !is_punct(tokens.get(index), ",") {
        return None;
    }
    let paste_index = skip_ws(tokens, index + 1);
    if !is_punct(tokens.get(paste_index), "##") {
        return None;
    }
    let arg_index = skip_ws(tokens, paste_index + 1);
    if variadic
        && is_ident(tokens.get(arg_index), "__VA_ARGS__")
        && !params.iter().any(|param| param == "__VA_ARGS__")
    {
        Some(arg_index)
    } else {
        None
    }
}

fn stringify_arg(anchor: &PpToken, arg: &[PpToken]) -> PpToken {
    let mut text = String::new();
    let mut need_space = false;
    for token in arg {
        if matches!(
            token.kind,
            PpTokenKind::Whitespace(_) | PpTokenKind::Newline(_)
        ) {
            if !text.is_empty() {
                need_space = true;
            }
            continue;
        }
        if need_space {
            text.push(' ');
            need_space = false;
        }
        // Only quotes and backslashes inside a string/character token
        // need another escape. Literal assembler macro arguments such as
        // \\sreg already have the spelling required in the resulting string.
        if matches!(
            token.kind,
            PpTokenKind::StringLit(_) | PpTokenKind::CharLit(_)
        ) {
            for c in token.text().chars() {
                if matches!(c, '\\' | '"') {
                    text.push('\\');
                }
                text.push(c);
            }
        } else {
            text.push_str(token.text());
        }
    }
    anchor.clone_with_text(PpTokenKind::StringLit(format!("\"{text}\"")))
}

fn join_variadic_args(args: &[Vec<PpToken>]) -> Vec<PpToken> {
    let mut out = Vec::new();
    for (index, arg) in args.iter().enumerate() {
        if index > 0 {
            if let Some(anchor) = arg.first().or_else(|| out.last()).cloned() {
                out.push(anchor.clone_with_text(PpTokenKind::Punct(",".to_string())));
                out.push(anchor.clone_with_text(PpTokenKind::Whitespace(" ".to_string())));
            }
        }
        out.extend(arg.clone());
    }
    out
}

fn trim_tokens(tokens: &[PpToken]) -> Vec<PpToken> {
    let start = tokens
        .iter()
        .position(|token| {
            !matches!(
                token.kind,
                PpTokenKind::Whitespace(_) | PpTokenKind::Newline(_)
            )
        })
        .unwrap_or(tokens.len());
    let end = tokens
        .iter()
        .rposition(|token| {
            !matches!(
                token.kind,
                PpTokenKind::Whitespace(_) | PpTokenKind::Newline(_)
            )
        })
        .map(|index| index + 1)
        .unwrap_or(start);
    tokens[start..end].to_vec()
}

fn skip_ws(tokens: &[PpToken], mut index: usize) -> usize {
    while matches!(
        tokens.get(index).map(|token| &token.kind),
        Some(PpTokenKind::Whitespace(_) | PpTokenKind::Newline(_))
    ) {
        index += 1;
    }
    index
}

fn param_index_at(
    tokens: &[PpToken],
    index: usize,
    params: &[String],
    variadic: bool,
) -> Option<usize> {
    let PpTokenKind::Ident(name) = &tokens.get(index)?.kind else {
        return None;
    };
    if variadic && name == "__VA_ARGS__" && !params.iter().any(|param| param == "__VA_ARGS__") {
        Some(params.len())
    } else {
        params.iter().position(|param| param == name)
    }
}

fn macro_arg<'a>(
    param_index: usize,
    fixed_args: &'a [Vec<PpToken>],
    joined_variadic_args: &'a [PpToken],
) -> &'a [PpToken] {
    fixed_args
        .get(param_index)
        .map(Vec::as_slice)
        .unwrap_or(joined_variadic_args)
}

fn adjacent_to_paste(tokens: &[PpToken], index: usize) -> bool {
    let previous = tokens[..index]
        .iter()
        .rposition(|token| !matches!(token.kind, PpTokenKind::Whitespace(_)))
        .and_then(|index| tokens.get(index));
    let next = tokens[index + 1..]
        .iter()
        .position(|token| !matches!(token.kind, PpTokenKind::Whitespace(_)))
        .and_then(|offset| tokens.get(index + 1 + offset));
    is_punct(previous, "##") || is_punct(next, "##")
}

fn is_ident(token: Option<&PpToken>, expected: &str) -> bool {
    matches!(token.map(|token| &token.kind), Some(PpTokenKind::Ident(name)) if name == expected)
}

fn is_punct(token: Option<&PpToken>, expected: &str) -> bool {
    matches!(token.map(|token| &token.kind), Some(PpTokenKind::Punct(value)) if value == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(tokens: &[PpToken]) -> String {
        tokens.iter().map(PpToken::text).collect()
    }

    struct TestBuiltinHooks {
        file: String,
        line: usize,
        counter: usize,
    }

    impl MacroExpansionHooks for TestBuiltinHooks {
        fn expand_unknown_ident(
            &mut self,
            token: &PpToken,
            name: &str,
        ) -> Result<Option<Vec<PpToken>>, String> {
            let kind = match name {
                "__LINE__" => PpTokenKind::Number(self.line.to_string()),
                "__FILE__" => PpTokenKind::StringLit(format!("\"{}\"", self.file)),
                "__COUNTER__" => {
                    let counter = self.counter;
                    self.counter += 1;
                    PpTokenKind::Number(counter.to_string())
                }
                _ => return Ok(None),
            };
            Ok(Some(vec![token.clone_with_text(kind)]))
        }
    }

    #[test]
    fn recursive_member_survives_argument_rescans() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("pid".into(), MacroDef::Object(lex("fields.pid")?));
        macros.insert(
            "wrap".into(),
            MacroDef::Function {
                params: vec!["x".into()],
                variadic: false,
                body: lex("x+x")?,
            },
        );
        assert_eq!(
            text(&expand_macros(&lex("wrap(wrap(s.pid))")?, &macros)?),
            "s.fields.pid+s.fields.pid+s.fields.pid+s.fields.pid"
        );
        Ok(())
    }

    #[test]
    fn assembly_pastes_section_names_and_escapes() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "SECTION".into(),
            MacroDef::Function {
                params: vec!["n".into()],
                variadic: false,
                body: lex(r".initcall##n##.init .L_##\name")?,
            },
        );
        let input = lex("SECTION(0)")?;
        assert!(expand_macros(&input, &macros).is_err());
        macros.insert("__ASSEMBLER__".into(), MacroDef::Object(lex("1")?));
        assert_eq!(
            text(&expand_macros(&input, &macros)?),
            r".initcall0.init .L_\name"
        );
        Ok(())
    }

    #[test]
    fn completed_paste_can_be_used_by_the_selected_function() -> Result<(), String> {
        let mut macros = MacroTable::new();
        for (name, params, body) in [
            ("JOIN", vec!["a", "b"], "a ## b"),
            ("F1", vec!["x"], "JOIN(G, 1)(x)"),
            ("G1", vec!["x"], "x+x"),
        ] {
            macros.insert(
                name.into(),
                MacroDef::Function {
                    params: params.into_iter().map(String::from).collect(),
                    variadic: false,
                    body: lex(body)?,
                },
            );
        }
        macros.insert("START".into(), MacroDef::Object(lex("JOIN(F,")?));
        for input in ["JOIN(F,1)(2)", "START 1)(2)"] {
            assert_eq!(text(&expand_macros(&lex(input)?, &macros)?), "2+2");
        }
        Ok(())
    }

    #[test]
    fn expands_object_macros() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("A".to_string(), MacroDef::Object(lex("42")?));
        assert_eq!(text(&expand_macros(&lex("A")?, &macros)?), "42");
        Ok(())
    }

    #[test]
    fn macro_stats_count_only_successful_function_expansions() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "F".to_string(),
            MacroDef::Function {
                params: vec!["value".to_string()],
                variadic: false,
                body: lex("value")?,
            },
        );
        let tokens = lex("F(1, 2) F(3)")?;
        let mut hooks = NoMacroExpansionHooks;
        let mut stats = MacroExpansionStats::new(true);
        let expanded =
            expand_macros_inner(&tokens, &macros, &mut hooks, &mut Vec::new(), &mut stats, 0)?;
        assert_eq!(text(&expanded), "F(1, 2) 3");
        assert_eq!(stats.function_expansions, 1);
        assert_eq!(stats.by_name.get("F"), Some(&1));
        Ok(())
    }

    #[test]
    fn rejects_excessively_deep_macro_expansion() -> Result<(), String> {
        let mut macros = MacroTable::new();
        for index in 0..=MAX_MACRO_EXPANSION_DEPTH {
            let name = format!("M{index}");
            let replacement = format!("M{}", index + 1);
            macros.insert(name, MacroDef::Object(lex(&replacement)?));
        }
        macros.insert(
            format!("M{}", MAX_MACRO_EXPANSION_DEPTH + 1),
            MacroDef::Object(lex("0")?),
        );

        let error = expand_macros(&lex("M0")?, &macros).expect_err("deep expansion should fail");
        assert!(
            error.contains("macro expansion nested too deeply"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn rescans_object_replacements() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("A".to_string(), MacroDef::Object(lex("B")?));
        macros.insert("B".to_string(), MacroDef::Object(lex("42")?));
        assert_eq!(text(&expand_macros(&lex("A")?, &macros)?), "42");
        Ok(())
    }

    #[test]
    fn object_macro_naming_function_macro_takes_following_arguments() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "F".to_string(),
            MacroDef::Function {
                params: vec!["a".to_string(), "b".to_string()],
                variadic: false,
                body: lex("((a)+(b))")?,
            },
        );
        macros.insert("G".to_string(), MacroDef::Object(lex("F")?));
        macros.insert("H".to_string(), MacroDef::Object(lex("G")?));
        assert_eq!(text(&expand_macros(&lex("G(1,2)")?, &macros)?), "((1)+(2))");
        assert_eq!(
            text(&expand_macros(&lex("H (3,4) + G(5,6)")?, &macros)?),
            "((3)+(4)) + ((5)+(6))"
        );
        // Without a following argument list the name is left alone.
        assert_eq!(text(&expand_macros(&lex("x = H;")?, &macros)?), "x = F;");
        Ok(())
    }

    #[test]
    fn function_macro_returning_function_macro_name_takes_following_arguments() -> Result<(), String>
    {
        let mut macros = MacroTable::new();
        macros.insert(
            "F".to_string(),
            MacroDef::Function {
                params: vec!["a".to_string()],
                variadic: false,
                body: lex("[a]")?,
            },
        );
        macros.insert(
            "ID".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string()],
                variadic: false,
                body: lex("x")?,
            },
        );
        assert_eq!(text(&expand_macros(&lex("ID(F)(9)")?, &macros)?), "[9]");
        Ok(())
    }

    #[test]
    fn argument_prescan_keeps_enclosing_macro_disabled() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "GLOBAL".to_string(),
            MacroDef::Function {
                params: vec!["t".to_string(), "v".to_string()],
                variadic: false,
                body: lex("v")?,
            },
        );
        macros.insert(
            "vfsList".to_string(),
            MacroDef::Object(lex("GLOBAL(int*, vfsList)")?),
        );
        assert_eq!(
            text(&expand_macros(&lex("vfsList = 0;")?, &macros)?),
            "vfsList = 0;"
        );
        Ok(())
    }

    #[test]
    fn pasted_function_macro_name_from_nested_expansion_takes_following_arguments(
    ) -> Result<(), String> {
        let function = |params: &[&str], variadic: bool, body: &str| -> Result<MacroDef, String> {
            Ok(MacroDef::Function {
                params: params.iter().map(|p| p.to_string()).collect(),
                variadic,
                body: lex(body)?,
            })
        };
        let mut macros = MacroTable::new();
        macros.insert("PASTE_".to_string(), function(&["a", "b"], false, "a##b")?);
        macros.insert(
            "PASTE".to_string(),
            function(&["a", "b"], false, "PASTE_(a,b)")?,
        );
        macros.insert(
            "CALL".to_string(),
            function(&["n"], true, "PASTE(F_, n) (__VA_ARGS__)")?,
        );
        macros.insert(
            "F_2".to_string(),
            function(&["x", "y"], false, "((x)+(y))")?,
        );
        macros.insert("F_1".to_string(), function(&["x"], false, "[x]")?);
        assert_eq!(
            text(&expand_macros(&lex("CALL(2, 3, 4)")?, &macros)?),
            "((3)+(4))"
        );
        assert_eq!(text(&expand_macros(&lex("CALL(1, 9)")?, &macros)?), "[9]");
        Ok(())
    }

    #[test]
    fn object_macro_token_paste_is_rescanned() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("KW".to_string(), MacroDef::Object(lex("in ## t")?));
        macros.insert("int".to_string(), MacroDef::Object(lex("long")?));
        assert_eq!(
            text(&expand_macros(&lex("KW value")?, &macros)?),
            "long value"
        );
        Ok(())
    }

    #[test]
    fn leaves_self_recursion_disabled() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("A".to_string(), MacroDef::Object(lex("A")?));
        assert_eq!(text(&expand_macros(&lex("A")?, &macros)?), "A");
        Ok(())
    }

    #[test]
    fn leaves_indirect_object_recursion_disabled() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("A".to_string(), MacroDef::Object(lex("B")?));
        macros.insert("B".to_string(), MacroDef::Object(lex("A")?));
        assert_eq!(text(&expand_macros(&lex("A")?, &macros)?), "A");
        Ok(())
    }

    #[test]
    fn leaves_indirect_function_recursion_disabled() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "A".to_string(),
            MacroDef::Function {
                params: Vec::new(),
                variadic: false,
                body: lex("B()")?,
            },
        );
        macros.insert(
            "B".to_string(),
            MacroDef::Function {
                params: Vec::new(),
                variadic: false,
                body: lex("A()")?,
            },
        );
        assert_eq!(text(&expand_macros(&lex("A()")?, &macros)?), "A()");
        Ok(())
    }

    #[test]
    fn expands_function_macros_with_argument_prescan() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("A".to_string(), MacroDef::Object(lex("40")?));
        macros.insert(
            "ADD".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string(), "y".to_string()],
                variadic: false,
                body: lex("x + y")?,
            },
        );
        assert_eq!(text(&expand_macros(&lex("ADD(A, 2)")?, &macros)?), "40 + 2");
        Ok(())
    }

    #[test]
    fn rejects_unterminated_function_macro_invocation() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "ADD".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string(), "y".to_string()],
                variadic: false,
                body: lex("x + y")?,
            },
        );
        assert!(expand_macros(&lex("ADD(1, 2")?, &macros).is_err());
        Ok(())
    }

    #[test]
    fn expands_function_macros_across_newline_before_arguments() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "EMPTY".to_string(),
            MacroDef::Function {
                params: Vec::new(),
                variadic: true,
                body: Vec::new(),
            },
        );
        assert_eq!(
            text(&expand_macros(
                &lex("value EMPTY\n(ignored)\n= 1")?,
                &macros
            )?),
            "value \n= 1"
        );
        Ok(())
    }

    #[test]
    fn stringifies_raw_arguments() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("A".to_string(), MacroDef::Object(lex("40")?));
        macros.insert(
            "STR".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string()],
                variadic: false,
                body: lex("#x")?,
            },
        );
        assert_eq!(
            text(&expand_macros(&lex("STR(A + 2)")?, &macros)?),
            "\"A + 2\""
        );
        Ok(())
    }

    #[test]
    fn stringification_normalizes_whitespace_and_comments() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "STR".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string()],
                variadic: false,
                body: lex("# x")?,
            },
        );
        assert_eq!(
            text(&expand_macros(
                &lex("STR(  a/* hidden */\t+\n b  )")?,
                &macros
            )?),
            "\"a + b\""
        );
        Ok(())
    }

    #[test]
    fn stringification_escapes_literals_after_whitespace_normalization() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "STR".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string()],
                variadic: false,
                body: lex("#x")?,
            },
        );
        assert_eq!(
            text(&expand_macros(&lex("STR(\"a\\\\b\" '\"')")?, &macros)?),
            "\"\\\"a\\\\\\\\b\\\" '\\\"'\""
        );
        Ok(())
    }

    #[test]
    fn pastes_raw_arguments_then_rescans() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert("xy".to_string(), MacroDef::Object(lex("42")?));
        macros.insert(
            "CAT".to_string(),
            MacroDef::Function {
                params: vec!["a".to_string(), "b".to_string()],
                variadic: false,
                body: lex("a ## b")?,
            },
        );
        assert_eq!(text(&expand_macros(&lex("CAT(x, y)")?, &macros)?), "42");
        Ok(())
    }

    #[test]
    fn token_paste_accepts_unicode_identifiers() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "CAT".to_string(),
            MacroDef::Function {
                params: vec!["a".to_string(), "b".to_string()],
                variadic: false,
                body: lex("a ## b")?,
            },
        );
        assert_eq!(text(&expand_macros(&lex("CAT(α, β)")?, &macros)?), "αβ");
        Ok(())
    }

    #[test]
    fn token_paste_with_empty_argument_elides_paste_operator() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "LEFT".to_string(),
            MacroDef::Function {
                params: vec!["suffix".to_string()],
                variadic: false,
                body: lex("my_ffs ## suffix (x)")?,
            },
        );
        macros.insert(
            "RIGHT".to_string(),
            MacroDef::Function {
                params: vec!["prefix".to_string()],
                variadic: false,
                body: lex("prefix ## my_ffs (x)")?,
            },
        );
        assert_eq!(
            text(&expand_macros(&lex("LEFT()")?, &macros)?),
            "my_ffs (x)"
        );
        assert_eq!(
            text(&expand_macros(&lex("RIGHT()")?, &macros)?),
            "my_ffs (x)"
        );
        Ok(())
    }

    #[test]
    fn rejects_token_paste_that_does_not_form_single_token() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "BAD".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string()],
                variadic: false,
                body: lex("x ## +")?,
            },
        );
        assert!(expand_macros(&lex("BAD(a)")?, &macros).is_err());
        Ok(())
    }

    #[test]
    fn handles_va_opt() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "CALL".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string()],
                variadic: true,
                body: lex("f(x __VA_OPT__(,) __VA_ARGS__)")?,
            },
        );
        assert_eq!(text(&expand_macros(&lex("CALL(1)")?, &macros)?), "f(1  )");
        assert_eq!(
            text(&expand_macros(&lex("CALL(1, 2)")?, &macros)?),
            "f(1 , 2)"
        );
        Ok(())
    }

    #[test]
    fn elides_comma_before_missing_va_args_with_gnu_paste() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "LOG".to_string(),
            MacroDef::Function {
                params: vec!["fmt".to_string()],
                variadic: true,
                body: lex("printf(fmt, ## __VA_ARGS__)")?,
            },
        );
        assert_eq!(
            text(&expand_macros(&lex("LOG(\"ok\")")?, &macros)?),
            "printf(\"ok\")"
        );
        assert_eq!(
            text(&expand_macros(&lex("LOG(\"%d\", 7)")?, &macros)?),
            "printf(\"%d\",7)"
        );
        Ok(())
    }

    #[test]
    fn keeps_comma_for_present_but_empty_va_args_with_gnu_paste() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "LOG".to_string(),
            MacroDef::Function {
                params: vec!["fmt".to_string()],
                variadic: true,
                body: lex("printf(fmt, ## __VA_ARGS__)")?,
            },
        );
        assert_eq!(
            text(&expand_macros(&lex("LOG(\"ok\",)")?, &macros)?),
            "printf(\"ok\",)"
        );
        Ok(())
    }

    #[test]
    fn va_opt_handles_nested_parentheses_and_empty_variadic_argument() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "WRAP".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string()],
                variadic: true,
                body: lex("f(x __VA_OPT__(, g(__VA_ARGS__)))")?,
            },
        );
        assert_eq!(text(&expand_macros(&lex("WRAP(1)")?, &macros)?), "f(1 )");
        assert_eq!(text(&expand_macros(&lex("WRAP(1,)")?, &macros)?), "f(1 )");
        assert_eq!(
            text(&expand_macros(&lex("WRAP(1, h(2, 3))")?, &macros)?),
            "f(1 , g(h(2, 3)))"
        );
        Ok(())
    }

    #[test]
    fn va_opt_expands_when_any_variadic_argument_has_tokens() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "M".to_string(),
            MacroDef::Function {
                params: Vec::new(),
                variadic: true,
                body: lex("a __VA_OPT__(+ __VA_ARGS__)")?,
            },
        );
        assert_eq!(text(&expand_macros(&lex("M()")?, &macros)?), "a ");
        assert_eq!(text(&expand_macros(&lex("M( )")?, &macros)?), "a ");
        assert_eq!(text(&expand_macros(&lex("M(1, 2)")?, &macros)?), "a + 1, 2");
        Ok(())
    }

    #[test]
    fn hook_expands_unknown_builtin_like_identifiers() -> Result<(), String> {
        let macros = MacroTable::new();
        let mut hooks = TestBuiltinHooks {
            file: "main.c".to_string(),
            line: 27,
            counter: 0,
        };
        assert_eq!(
            text(&expand_macros_with_hooks(
                &lex("__LINE__ __FILE__ __COUNTER__ __COUNTER__ unknown")?,
                &macros,
                &mut hooks,
            )?),
            "27 \"main.c\" 0 1 unknown"
        );
        Ok(())
    }

    #[test]
    fn hook_expands_during_object_macro_rescan() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "LOCATION".to_string(),
            MacroDef::Object(lex("__FILE__:__LINE__")?),
        );
        let mut hooks = TestBuiltinHooks {
            file: "nested.c".to_string(),
            line: 9,
            counter: 0,
        };
        assert_eq!(
            text(&expand_macros_with_hooks(
                &lex("LOCATION")?,
                &macros,
                &mut hooks,
            )?),
            "\"nested.c\":9"
        );
        Ok(())
    }

    #[test]
    fn hook_expands_during_function_argument_prescan() -> Result<(), String> {
        let mut macros = MacroTable::new();
        macros.insert(
            "ID".to_string(),
            MacroDef::Function {
                params: vec!["x".to_string()],
                variadic: false,
                body: lex("x")?,
            },
        );
        let mut hooks = TestBuiltinHooks {
            file: "unused.c".to_string(),
            line: 41,
            counter: 0,
        };
        assert_eq!(
            text(&expand_macros_with_hooks(
                &lex("ID(__COUNTER__) ID(__COUNTER__)")?,
                &macros,
                &mut hooks,
            )?),
            "0 1"
        );
        Ok(())
    }
}
