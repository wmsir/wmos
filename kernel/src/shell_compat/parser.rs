//! POSIX / Bash / Zsh shell language parser, expansion engine, control flow & script runner.
//!
//! Pure `#![no_std]` (`alloc`), 100% Stable Rust, pure integer arithmetic.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::auth;
use crate::boot_info::BootSummary;
use crate::fs;
use crate::gfx::color::{self, Color};
use crate::shell::{ShellAction, TerminalState};
use crate::shell_compat::{self, fs_utils, glob_match, CompatResult, ShellContext, ShellOut};

const MAX_EVAL_DEPTH: usize = 8;
const MAX_CMD_SUBST_DEPTH: usize = 4;
const MAX_ALIAS_DEPTH: usize = 4;
const MAX_LOOP_ITERS: usize = 256;
const MAX_ARITH_DEPTH: usize = 32;
const MAX_BRACE_EXPAND: usize = 64;
const MAX_BRACE_DEPTH: usize = 4;

const PARSER_BUILTINS: &[&str] = &[
    ":",
    ".",
    "[",
    "[[",
    "alias",
    "bash",
    "break",
    "builtin",
    "cd",
    "command",
    "continue",
    "dirs",
    "eval",
    "exit",
    "export",
    "false",
    "history",
    "popd",
    "printenv",
    "pushd",
    "return",
    "set",
    "sh",
    "source",
    "test",
    "true",
    "type",
    "ulimit",
    "umask",
    "unalias",
    "unset",
    "whereis",
    "which",
    "zsh",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlowControl {
    None,
    Break,
    Continue,
    Return(i32),
    Exit(i32),
}

struct ExecState {
    positional: Vec<String>,
    arg0: String,
    eval_depth: usize,
    subst_depth: usize,
    errexit: bool,
    nounset: bool,
    pipefail: bool,
    flow: FlowControl,
    script_mode: bool,
    alias_stack: Vec<String>,
    last_subst_code: Option<i32>,
}

impl ExecState {
    fn interactive() -> Self {
        Self {
            positional: Vec::new(),
            arg0: String::from("/bin/wsh"),
            eval_depth: 0,
            subst_depth: 0,
            errexit: false,
            nounset: false,
            pipefail: false,
            flow: FlowControl::None,
            script_mode: false,
            alias_stack: Vec::new(),
            last_subst_code: None,
        }
    }
}

struct EvalOutput {
    lines: ShellOut,
    exit_code: i32,
    action: ShellAction,
}

impl EvalOutput {
    fn empty(code: i32) -> Self {
        Self {
            lines: Vec::new(),
            exit_code: code,
            action: ShellAction::None,
        }
    }

    fn ok_lines(lines: ShellOut) -> Self {
        Self {
            lines,
            exit_code: 0,
            action: ShellAction::None,
        }
    }

    fn err(msg: String, code: i32) -> Self {
        Self {
            lines: vec![(msg, color::DOT_RED)],
            exit_code: code,
            action: ShellAction::None,
        }
    }
}

/// Expands history bang references (`!!`, `!n`, `!-n`, `!prefix`) outside single quotes.
/// Leaves POSIX pipeline negation (`! cmd`), `!=`, and trailing `!` untouched.
pub fn expand_history_bang(line: &str, history: &[String]) -> Result<Option<String>, String> {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    let mut in_single = false;
    let mut escaped = false;
    let mut changed = false;

    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            if let Some(ch) = line[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                i += 1;
            }
            escaped = false;
            continue;
        }
        if b == b'\\' && !in_single {
            out.push('\\');
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' {
            in_single = !in_single;
            out.push('\'');
            i += 1;
            continue;
        }
        if !in_single && b == b'!' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            let prev_ok = i == 0
                || matches!(
                    bytes[i - 1],
                    b' ' | b'\t' | b';' | b'|' | b'&' | b'(' | b'\n'
                );
            if next == b'!' {
                let Some(last) = history.last() else {
                    return Err(String::from("history: !!: event not found"));
                };
                out.push_str(last);
                i += 2;
                changed = true;
                continue;
            } else if prev_ok && next == b'-' && i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit()
            {
                let start = i + 2;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                let n = line[start..end].parse::<usize>().unwrap_or(0);
                if n == 0 || n > history.len() {
                    return Err(format!("history: !-{}: event not found", n));
                }
                out.push_str(&history[history.len() - n]);
                i = end;
                changed = true;
                continue;
            } else if prev_ok && next.is_ascii_digit() {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                let n = line[start..end].parse::<usize>().unwrap_or(0);
                if n == 0 || n > history.len() {
                    return Err(format!("history: !{}: event not found", n));
                }
                out.push_str(&history[n - 1]);
                i = end;
                changed = true;
                continue;
            } else if prev_ok && (next.is_ascii_alphabetic() || next == b'/' || next == b'.') {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && !bytes[end].is_ascii_whitespace()
                    && !matches!(bytes[end], b';' | b'|' | b'&' | b'>' | b'<' | b'"' | b'\'')
                {
                    end += 1;
                }
                let prefix = &line[start..end];
                if let Some(found) = history.iter().rev().find(|h| h.starts_with(prefix)) {
                    out.push_str(found);
                    i = end;
                    changed = true;
                    continue;
                } else {
                    return Err(format!("history: !{}: event not found", prefix));
                }
            }
        }
        if let Some(ch) = line[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    if changed {
        Ok(Some(out))
    } else {
        Ok(None)
    }
}

/// Top-level entry point called by `TerminalState::execute_line`.
pub fn execute_line_full(
    term: &mut TerminalState,
    raw_line: &str,
    summary: &BootSummary,
) -> ShellAction {
    let mut state = ExecState::interactive();
    if raw_line.contains('\n') {
        state.script_mode = true;
    }

    let effective_line = match expand_history_bang(raw_line, &term.history) {
        Ok(Some(expanded)) => expanded,
        Ok(None) => String::from(raw_line),
        Err(err) => {
            term.push_line(&err, color::DOT_RED);
            term.set_exit_code(1);
            return ShellAction::None;
        }
    };

    let res = eval_source(term, &effective_line, None, summary, &mut state);
    for (text, col) in res.lines {
        term.push_line(&text, col);
    }
    term.set_exit_code(res.exit_code);
    res.action
}

/// Public single-command dispatch entry used by `sudo` in `shell.rs` and by the parser itself.
pub fn dispatch_command(
    term: &mut TerminalState,
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
) -> (ShellOut, i32, ShellAction) {
    let mut state = ExecState::interactive();
    let res = dispatch_command_inner(term, prog, args, stdin, summary, &mut state, false, false);
    term.set_exit_code(res.exit_code);
    (res.lines, res.exit_code, res.action)
}

fn eval_source(
    term: &mut TerminalState,
    src: &str,
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    if state.eval_depth >= MAX_EVAL_DEPTH {
        return EvalOutput::err(String::from("shell: maximum recursion depth exceeded"), 1);
    }
    let tokens = tokenize_shell(src, state.script_mode);
    if tokens.is_empty() {
        return EvalOutput::empty(term.last_exit_code);
    }
    let mut parser = Parser::new(tokens);
    match parser.parse_program() {
        Ok(lists) => {
            state.eval_depth += 1;
            let mut combined_lines: ShellOut = Vec::new();
            let mut last_code = 0i32;
            let mut action = ShellAction::None;
            for list in lists {
                let res = eval_list(term, &list, stdin, summary, state);
                combined_lines.extend(res.lines);
                last_code = res.exit_code;
                if res.action != ShellAction::None {
                    action = res.action;
                }
                term.set_exit_code(last_code);
                if state.flow != FlowControl::None {
                    break;
                }
                if state.errexit && last_code != 0 {
                    break;
                }
            }
            state.eval_depth -= 1;
            match state.flow {
                FlowControl::Exit(code) => {
                    last_code = code;
                    if state.eval_depth == 0 {
                        state.flow = FlowControl::None;
                    }
                }
                FlowControl::Return(code) => {
                    last_code = code;
                    if state.eval_depth == 0 {
                        state.flow = FlowControl::None;
                    }
                }
                _ => {}
            }
            EvalOutput {
                lines: combined_lines,
                exit_code: last_code,
                action,
            }
        }
        Err(msg) => EvalOutput::err(format!("syntax error: {}", msg), 2),
    }
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Semi,
    DoubleSemi,
    AndIf,
    OrIf,
    Pipe,
    Newline,
    RedirOut(u8),
    RedirAppend(u8),
    RedirIn,
    HereStr,
    RedirBothOut,
    RedirBothAppend,
    RedirErrToOut,
    RedirOutToErr,
    RParen,
}

fn tokenize_shell(input: &str, script_mode: bool) -> Vec<Token> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut at_cmd_start = true;
    let mut cmd_first_word: Option<String> = None;

    while i < len {
        let b = bytes[i];
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < len && bytes[i + 1] == b'\n' {
            i += 2;
            continue;
        }
        if b == b'\n' {
            tokens.push(Token::Newline);
            at_cmd_start = true;
            cmd_first_word = None;
            i += 1;
            continue;
        }
        if b == b'#' {
            let is_qq_channel = !script_mode
                && matches!(cmd_first_word.as_deref(), Some("qq" | "chat"))
                && i + 1 < len
                && (bytes[i + 1].is_ascii_alphanumeric()
                    || bytes[i + 1] == b'-'
                    || bytes[i + 1] == b'_');
            if !is_qq_channel {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
        }

        // Operators
        if b == b';' {
            if i + 1 < len && bytes[i + 1] == b';' {
                tokens.push(Token::DoubleSemi);
                i += 2;
            } else {
                tokens.push(Token::Semi);
                i += 1;
            }
            at_cmd_start = true;
            cmd_first_word = None;
            continue;
        }
        if b == b'&' {
            if i + 1 < len && bytes[i + 1] == b'&' {
                tokens.push(Token::AndIf);
                i += 2;
                at_cmd_start = true;
                cmd_first_word = None;
                continue;
            }
            if i + 2 < len && bytes[i + 1] == b'>' && bytes[i + 2] == b'>' {
                tokens.push(Token::RedirBothAppend);
                i += 3;
                continue;
            }
            if i + 1 < len && bytes[i + 1] == b'>' {
                tokens.push(Token::RedirBothOut);
                i += 2;
                continue;
            }
        }
        if b == b'|' {
            if i + 1 < len && bytes[i + 1] == b'|' {
                tokens.push(Token::OrIf);
                i += 2;
            } else {
                tokens.push(Token::Pipe);
                i += 1;
            }
            at_cmd_start = true;
            cmd_first_word = None;
            continue;
        }
        if b == b')' {
            tokens.push(Token::RParen);
            i += 1;
            continue;
        }
        if b == b'<' {
            if i + 2 < len && bytes[i + 1] == b'<' && bytes[i + 2] == b'<' {
                tokens.push(Token::HereStr);
                i += 3;
            } else {
                tokens.push(Token::RedirIn);
                i += 1;
            }
            continue;
        }
        if b == b'>' {
            if i + 1 < len && bytes[i + 1] == b'>' {
                tokens.push(Token::RedirAppend(1));
                i += 2;
            } else {
                tokens.push(Token::RedirOut(1));
                i += 1;
            }
            continue;
        }
        // FD-prefixed redirections: 2>&1, 1>&2, 2>>, 2>, 1>>, 1>
        if (b == b'1' || b == b'2') && i + 1 < len && bytes[i + 1] == b'>' {
            if i + 3 < len && bytes[i + 2] == b'&' {
                if b == b'2' && bytes[i + 3] == b'1' {
                    tokens.push(Token::RedirErrToOut);
                    i += 4;
                    continue;
                }
                if b == b'1' && bytes[i + 3] == b'2' {
                    tokens.push(Token::RedirOutToErr);
                    i += 4;
                    continue;
                }
            }
            let fd = b - b'0';
            if i + 2 < len && bytes[i + 2] == b'>' {
                tokens.push(Token::RedirAppend(fd));
                i += 3;
            } else {
                tokens.push(Token::RedirOut(fd));
                i += 2;
            }
            continue;
        }

        // Read word preserving quotes, escapes, $(...), $((...)), ${...}, `...`
        let word = scan_word(input, &mut i);
        if at_cmd_start {
            cmd_first_word = Some(word.clone());
            at_cmd_start = false;
        }
        tokens.push(Token::Word(word));
    }

    tokens
}

fn scan_word(input: &str, idx: &mut usize) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::new();
    let mut paren_depth = 0usize;

    while *idx < len {
        let b = bytes[*idx];
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'<' | b'>') {
            break;
        }
        if b == b'&' && *idx + 1 < len && (bytes[*idx + 1] == b'&' || bytes[*idx + 1] == b'>') {
            break;
        }
        if b == b')' && paren_depth == 0 {
            break;
        }
        if b == b'\\' {
            if *idx + 1 < len && bytes[*idx + 1] == b'\n' {
                *idx += 2;
                continue;
            }
            out.push('\\');
            *idx += 1;
            if *idx < len {
                if let Some(ch) = input[*idx..].chars().next() {
                    out.push(ch);
                    *idx += ch.len_utf8();
                }
            }
            continue;
        }
        if b == b'\'' {
            out.push('\'');
            *idx += 1;
            while *idx < len {
                if bytes[*idx] == b'\'' {
                    out.push('\'');
                    *idx += 1;
                    break;
                }
                if let Some(ch) = input[*idx..].chars().next() {
                    out.push(ch);
                    *idx += ch.len_utf8();
                } else {
                    break;
                }
            }
            continue;
        }
        if b == b'"' {
            scan_double_quoted(input, idx, &mut out);
            continue;
        }
        if b == b'$' && *idx + 1 < len {
            if bytes[*idx + 1] == b'(' {
                scan_dollar_paren(input, idx, &mut out);
                continue;
            }
            if bytes[*idx + 1] == b'{' {
                scan_dollar_brace(input, idx, &mut out);
                continue;
            }
        }
        if b == b'`' {
            scan_backtick(input, idx, &mut out);
            continue;
        }
        if b == b'(' {
            paren_depth += 1;
            out.push('(');
            *idx += 1;
            continue;
        }
        if b == b')' {
            paren_depth -= 1;
            out.push(')');
            *idx += 1;
            continue;
        }
        if let Some(ch) = input[*idx..].chars().next() {
            out.push(ch);
            *idx += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn scan_double_quoted(input: &str, idx: &mut usize, out: &mut String) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    out.push('"');
    *idx += 1;
    while *idx < len {
        let b = bytes[*idx];
        if b == b'"' {
            out.push('"');
            *idx += 1;
            break;
        }
        if b == b'\\' {
            out.push('\\');
            *idx += 1;
            if *idx < len {
                if let Some(ch) = input[*idx..].chars().next() {
                    out.push(ch);
                    *idx += ch.len_utf8();
                }
            }
            continue;
        }
        if b == b'$' && *idx + 1 < len {
            if bytes[*idx + 1] == b'(' {
                scan_dollar_paren(input, idx, out);
                continue;
            }
            if bytes[*idx + 1] == b'{' {
                scan_dollar_brace(input, idx, out);
                continue;
            }
        }
        if b == b'`' {
            scan_backtick(input, idx, out);
            continue;
        }
        if let Some(ch) = input[*idx..].chars().next() {
            out.push(ch);
            *idx += ch.len_utf8();
        } else {
            break;
        }
    }
}

fn scan_dollar_paren(input: &str, idx: &mut usize, out: &mut String) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    // Handle both `$((...))` and `$(...)`
    let is_arith = *idx + 2 < len && bytes[*idx + 1] == b'(' && bytes[*idx + 2] == b'(';
    if is_arith {
        out.push_str("$((");
        *idx += 3;
        let mut depth = 0usize;
        while *idx < len {
            if bytes[*idx] == b')' && depth == 0 && *idx + 1 < len && bytes[*idx + 1] == b')' {
                out.push_str("))");
                *idx += 2;
                return;
            }
            if bytes[*idx] == b'(' {
                depth += 1;
            } else if bytes[*idx] == b')' && depth > 0 {
                depth -= 1;
            }
            if let Some(ch) = input[*idx..].chars().next() {
                out.push(ch);
                *idx += ch.len_utf8();
            } else {
                break;
            }
        }
        return;
    }

    out.push_str("$(");
    *idx += 2;
    let mut depth = 1usize;
    while *idx < len && depth > 0 {
        let b = bytes[*idx];
        if b == b'\\' {
            out.push('\\');
            *idx += 1;
            if *idx < len {
                if let Some(ch) = input[*idx..].chars().next() {
                    out.push(ch);
                    *idx += ch.len_utf8();
                }
            }
            continue;
        }
        if b == b'\'' {
            out.push('\'');
            *idx += 1;
            while *idx < len {
                if bytes[*idx] == b'\'' {
                    out.push('\'');
                    *idx += 1;
                    break;
                }
                if let Some(ch) = input[*idx..].chars().next() {
                    out.push(ch);
                    *idx += ch.len_utf8();
                } else {
                    break;
                }
            }
            continue;
        }
        if b == b'"' {
            scan_double_quoted(input, idx, out);
            continue;
        }
        if b == b'(' {
            depth += 1;
            out.push('(');
            *idx += 1;
            continue;
        }
        if b == b')' {
            depth -= 1;
            out.push(')');
            *idx += 1;
            continue;
        }
        if let Some(ch) = input[*idx..].chars().next() {
            out.push(ch);
            *idx += ch.len_utf8();
        } else {
            break;
        }
    }
}

fn scan_dollar_brace(input: &str, idx: &mut usize, out: &mut String) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    out.push_str("${");
    *idx += 2;
    let mut depth = 1usize;
    while *idx < len && depth > 0 {
        let b = bytes[*idx];
        if b == b'\\' {
            out.push('\\');
            *idx += 1;
            if *idx < len {
                if let Some(ch) = input[*idx..].chars().next() {
                    out.push(ch);
                    *idx += ch.len_utf8();
                }
            }
            continue;
        }
        if b == b'\'' {
            out.push('\'');
            *idx += 1;
            while *idx < len {
                if bytes[*idx] == b'\'' {
                    out.push('\'');
                    *idx += 1;
                    break;
                }
                if let Some(ch) = input[*idx..].chars().next() {
                    out.push(ch);
                    *idx += ch.len_utf8();
                } else {
                    break;
                }
            }
            continue;
        }
        if b == b'"' {
            scan_double_quoted(input, idx, out);
            continue;
        }
        if b == b'{' {
            depth += 1;
            out.push('{');
            *idx += 1;
            continue;
        }
        if b == b'}' {
            depth -= 1;
            out.push('}');
            *idx += 1;
            continue;
        }
        if let Some(ch) = input[*idx..].chars().next() {
            out.push(ch);
            *idx += ch.len_utf8();
        } else {
            break;
        }
    }
}

fn scan_backtick(input: &str, idx: &mut usize, out: &mut String) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    out.push('`');
    *idx += 1;
    while *idx < len {
        let b = bytes[*idx];
        if b == b'\\' {
            out.push('\\');
            *idx += 1;
            if *idx < len {
                if let Some(ch) = input[*idx..].chars().next() {
                    out.push(ch);
                    *idx += ch.len_utf8();
                }
            }
            continue;
        }
        if b == b'`' {
            out.push('`');
            *idx += 1;
            break;
        }
        if let Some(ch) = input[*idx..].chars().next() {
            out.push(ch);
            *idx += ch.len_utf8();
        } else {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// AST & Recursive-Descent Parser
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListOp {
    Seq,
    And,
    Or,
}

struct List {
    first: Pipeline,
    rest: Vec<(ListOp, Pipeline)>,
}

struct Pipeline {
    negated: bool,
    commands: Vec<Command>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RedirKind {
    Out(u8),
    Append(u8),
    In,
    HereStr,
    BothOut,
    BothAppend,
    ErrToOut,
    OutToErr,
}

#[derive(Clone)]
struct Redir {
    kind: RedirKind,
    target: String,
}

enum Command {
    Simple {
        words: Vec<String>,
        redirs: Vec<Redir>,
    },
    If {
        branches: Vec<(List, List)>,
        else_body: Option<List>,
        redirs: Vec<Redir>,
    },
    For {
        var: String,
        items: Vec<String>,
        has_in: bool,
        body: List,
        redirs: Vec<Redir>,
    },
    While {
        until: bool,
        cond: List,
        body: List,
        redirs: Vec<Redir>,
    },
    Case {
        word: String,
        arms: Vec<(Vec<String>, List)>,
        redirs: Vec<Redir>,
    },
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_word(&self) -> Option<&str> {
        match self.peek() {
            Some(Token::Word(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    fn bump(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek(), Some(Token::Newline)) {
            self.pos += 1;
        }
    }

    fn skip_seps(&mut self) {
        while matches!(self.peek(), Some(Token::Newline | Token::Semi)) {
            self.pos += 1;
        }
    }

    fn parse_program(&mut self) -> Result<Vec<List>, String> {
        let mut lists = Vec::new();
        self.skip_seps();
        while self.peek().is_some() {
            lists.push(self.parse_list(&[])?);
            self.skip_seps();
        }
        Ok(lists)
    }

    fn is_stop_word(&self, stops: &[&str]) -> bool {
        if let Some(w) = self.peek_word() {
            return stops.iter().any(|&s| s == w);
        }
        matches!(self.peek(), Some(Token::DoubleSemi)) && stops.contains(&";;")
    }

    fn parse_list(&mut self, stops: &[&str]) -> Result<List, String> {
        self.skip_newlines();
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();
        loop {
            match self.peek() {
                Some(Token::AndIf) => {
                    self.pos += 1;
                    self.skip_newlines();
                    if self.peek().is_none() || self.is_stop_word(stops) {
                        break;
                    }
                    rest.push((ListOp::And, self.parse_pipeline()?));
                }
                Some(Token::OrIf) => {
                    self.pos += 1;
                    self.skip_newlines();
                    if self.peek().is_none() || self.is_stop_word(stops) {
                        break;
                    }
                    rest.push((ListOp::Or, self.parse_pipeline()?));
                }
                Some(Token::Semi | Token::Newline) => {
                    self.pos += 1;
                    self.skip_seps();
                    if self.peek().is_none() || self.is_stop_word(stops) {
                        break;
                    }
                    if matches!(self.peek(), Some(Token::DoubleSemi)) {
                        break;
                    }
                    rest.push((ListOp::Seq, self.parse_pipeline()?));
                }
                _ => break,
            }
        }
        Ok(List { first, rest })
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline, String> {
        let negated = if self.peek_word() == Some("!") {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut commands = Vec::new();
        commands.push(self.parse_command()?);
        while matches!(self.peek(), Some(Token::Pipe)) {
            self.pos += 1;
            self.skip_newlines();
            commands.push(self.parse_command()?);
        }
        Ok(Pipeline { negated, commands })
    }

    fn parse_command(&mut self) -> Result<Command, String> {
        match self.peek_word() {
            Some("if") => self.parse_if(),
            Some("for") => self.parse_for(),
            Some("while") => self.parse_while(false),
            Some("until") => self.parse_while(true),
            Some("case") => self.parse_case(),
            Some("[[") => self.parse_extended_test(),
            _ => self.parse_simple(),
        }
    }

    fn parse_extended_test(&mut self) -> Result<Command, String> {
        let mut words = Vec::new();
        if let Some(Token::Word(open)) = self.bump() {
            words.push(open);
        }
        let mut closed = false;
        while let Some(tok) = self.bump() {
            match tok {
                Token::Word(w) => {
                    let is_close = w == "]]";
                    words.push(w);
                    if is_close {
                        closed = true;
                        break;
                    }
                }
                Token::AndIf => words.push(String::from("&&")),
                Token::OrIf => words.push(String::from("||")),
                Token::RedirIn => words.push(String::from("<")),
                Token::RedirOut(1) => words.push(String::from(">")),
                Token::RParen => words.push(String::from(")")),
                Token::Newline => continue,
                _ => return Err(String::from("unexpected token inside '[['")),
            }
        }
        if !closed {
            return Err(String::from("missing closing ']]'"));
        }
        let redirs = self.parse_redirs()?;
        Ok(Command::Simple { words, redirs })
    }

    fn parse_redirs(&mut self) -> Result<Vec<Redir>, String> {
        let mut redirs = Vec::new();
        while let Some(r) = self.try_parse_redir()? {
            redirs.push(r);
        }
        Ok(redirs)
    }

    fn try_parse_redir(&mut self) -> Result<Option<Redir>, String> {
        let kind = match self.peek() {
            Some(Token::RedirOut(fd)) => RedirKind::Out(*fd),
            Some(Token::RedirAppend(fd)) => RedirKind::Append(*fd),
            Some(Token::RedirIn) => RedirKind::In,
            Some(Token::HereStr) => RedirKind::HereStr,
            Some(Token::RedirBothOut) => RedirKind::BothOut,
            Some(Token::RedirBothAppend) => RedirKind::BothAppend,
            Some(Token::RedirErrToOut) => RedirKind::ErrToOut,
            Some(Token::RedirOutToErr) => RedirKind::OutToErr,
            _ => return Ok(None),
        };
        self.pos += 1;
        if matches!(kind, RedirKind::ErrToOut | RedirKind::OutToErr) {
            return Ok(Some(Redir {
                kind,
                target: String::new(),
            }));
        }
        match self.bump() {
            Some(Token::Word(t)) => Ok(Some(Redir { kind, target: t })),
            _ => Err(String::from("expected filename after redirection operator")),
        }
    }

    fn parse_simple(&mut self) -> Result<Command, String> {
        let mut words = Vec::new();
        let mut redirs = Vec::new();
        loop {
            if let Some(r) = self.try_parse_redir()? {
                redirs.push(r);
                continue;
            }
            match self.peek() {
                Some(Token::Word(_)) => {
                    if let Some(Token::Word(w)) = self.bump() {
                        words.push(w);
                    }
                }
                Some(Token::RParen) => {
                    self.pos += 1;
                    words.push(String::from(")"));
                }
                _ => break,
            }
        }
        if words.is_empty() && redirs.is_empty() {
            return Err(String::from("unexpected token or empty command"));
        }
        Ok(Command::Simple { words, redirs })
    }

    fn parse_if(&mut self) -> Result<Command, String> {
        self.pos += 1; // consume "if"
        let mut branches = Vec::new();
        let cond = self.parse_list(&["then"])?;
        self.skip_seps();
        if self.peek_word() != Some("then") {
            return Err(String::from("expected 'then' in if statement"));
        }
        self.pos += 1;
        let body = self.parse_list(&["elif", "else", "fi"])?;
        branches.push((cond, body));

        loop {
            self.skip_seps();
            if self.peek_word() == Some("elif") {
                self.pos += 1;
                let econd = self.parse_list(&["then"])?;
                self.skip_seps();
                if self.peek_word() != Some("then") {
                    return Err(String::from("expected 'then' after 'elif'"));
                }
                self.pos += 1;
                let ebody = self.parse_list(&["elif", "else", "fi"])?;
                branches.push((econd, ebody));
            } else {
                break;
            }
        }

        let else_body = if self.peek_word() == Some("else") {
            self.pos += 1;
            Some(self.parse_list(&["fi"])?)
        } else {
            None
        };

        self.skip_seps();
        if self.peek_word() != Some("fi") {
            return Err(String::from("expected 'fi' to close if statement"));
        }
        self.pos += 1;
        let redirs = self.parse_redirs()?;
        Ok(Command::If {
            branches,
            else_body,
            redirs,
        })
    }

    fn parse_for(&mut self) -> Result<Command, String> {
        self.pos += 1; // consume "for"
        let Some(Token::Word(var)) = self.bump() else {
            return Err(String::from("expected variable name after 'for'"));
        };
        if !is_valid_ident(&var) {
            return Err(format!("invalid loop variable '{}'", var));
        }
        self.skip_newlines();
        let mut items = Vec::new();
        let mut has_in = false;
        if self.peek_word() == Some("in") {
            has_in = true;
            self.pos += 1;
            while let Some(Token::Word(_)) = self.peek() {
                if self.peek_word() == Some("do") {
                    break;
                }
                if let Some(Token::Word(w)) = self.bump() {
                    items.push(w);
                }
            }
        }
        self.skip_seps();
        if self.peek_word() != Some("do") {
            return Err(String::from("expected 'do' in for loop"));
        }
        self.pos += 1;
        let body = self.parse_list(&["done"])?;
        self.skip_seps();
        if self.peek_word() != Some("done") {
            return Err(String::from("expected 'done' to close for loop"));
        }
        self.pos += 1;
        let redirs = self.parse_redirs()?;
        Ok(Command::For {
            var,
            items,
            has_in,
            body,
            redirs,
        })
    }

    fn parse_while(&mut self, until: bool) -> Result<Command, String> {
        self.pos += 1; // consume "while" / "until"
        let cond = self.parse_list(&["do"])?;
        self.skip_seps();
        if self.peek_word() != Some("do") {
            return Err(String::from("expected 'do' in while/until loop"));
        }
        self.pos += 1;
        let body = self.parse_list(&["done"])?;
        self.skip_seps();
        if self.peek_word() != Some("done") {
            return Err(String::from("expected 'done' to close while/until loop"));
        }
        self.pos += 1;
        let redirs = self.parse_redirs()?;
        Ok(Command::While {
            until,
            cond,
            body,
            redirs,
        })
    }

    fn parse_case(&mut self) -> Result<Command, String> {
        self.pos += 1; // consume "case"
        let Some(Token::Word(word)) = self.bump() else {
            return Err(String::from("expected word after 'case'"));
        };
        self.skip_newlines();
        if self.peek_word() != Some("in") {
            return Err(String::from("expected 'in' in case statement"));
        }
        self.pos += 1;

        let mut arms = Vec::new();
        loop {
            self.skip_seps();
            if self.peek_word() == Some("esac") {
                self.pos += 1;
                break;
            }
            if self.peek().is_none() {
                return Err(String::from("expected 'esac' to close case statement"));
            }
            let mut patterns = Vec::new();
            loop {
                match self.bump() {
                    Some(Token::Word(mut p)) => {
                        if let Some(stripped) = p.strip_prefix('(') {
                            p = String::from(stripped);
                        }
                        if !p.is_empty() {
                            patterns.push(p);
                        }
                    }
                    Some(Token::RParen) => break,
                    _ => return Err(String::from("expected pattern in case arm")),
                }
                match self.peek() {
                    Some(Token::Pipe) => {
                        self.pos += 1;
                    }
                    Some(Token::RParen) => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(String::from("expected ')' after case pattern")),
                }
            }
            self.skip_newlines();
            let body = if matches!(self.peek(), Some(Token::DoubleSemi))
                || self.peek_word() == Some("esac")
            {
                List {
                    first: Pipeline {
                        negated: false,
                        commands: Vec::new(),
                    },
                    rest: Vec::new(),
                }
            } else {
                self.parse_list(&[";;", "esac"])?
            };
            arms.push((patterns, body));
            self.skip_seps();
            if matches!(self.peek(), Some(Token::DoubleSemi)) {
                self.pos += 1;
            }
        }

        let redirs = self.parse_redirs()?;
        Ok(Command::Case { word, arms, redirs })
    }
}

// ---------------------------------------------------------------------------
// Evaluator: Lists, Pipelines, Commands, Redirections
// ---------------------------------------------------------------------------

fn eval_list(
    term: &mut TerminalState,
    list: &List,
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    let mut lines = Vec::new();
    let mut action = ShellAction::None;

    let first_res = eval_pipeline(term, &list.first, stdin, summary, state);
    lines.extend(first_res.lines);
    let mut last_code = first_res.exit_code;
    if first_res.action != ShellAction::None {
        action = first_res.action;
    }
    term.set_exit_code(last_code);

    for (op, pipe) in &list.rest {
        if state.flow != FlowControl::None {
            break;
        }
        let should_run = match op {
            ListOp::Seq => true,
            ListOp::And => last_code == 0,
            ListOp::Or => last_code != 0,
        };
        if !should_run {
            continue;
        }
        let r = eval_pipeline(term, pipe, stdin, summary, state);
        lines.extend(r.lines);
        last_code = r.exit_code;
        if r.action != ShellAction::None {
            action = r.action;
        }
        term.set_exit_code(last_code);
        if state.errexit && last_code != 0 && *op == ListOp::Seq {
            break;
        }
    }

    EvalOutput {
        lines,
        exit_code: last_code,
        action,
    }
}

fn eval_pipeline(
    term: &mut TerminalState,
    pipe: &Pipeline,
    initial_stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    if pipe.commands.is_empty() {
        return EvalOutput::empty(0);
    }

    let mut pipe_in: Option<String> = initial_stdin.map(String::from);
    let mut err_lines: ShellOut = Vec::new();
    let mut final_lines: ShellOut = Vec::new();
    let mut last_code = 0i32;
    let mut pipefail_code = 0i32;
    let mut action = ShellAction::None;

    let n = pipe.commands.len();
    for (idx, cmd) in pipe.commands.iter().enumerate() {
        let res = eval_command(term, cmd, pipe_in.as_deref(), summary, state);
        if res.action != ShellAction::None {
            action = res.action;
        }
        last_code = res.exit_code;
        if last_code != 0 {
            pipefail_code = last_code;
        }
        if idx + 1 < n {
            let mut next_buf = String::new();
            for (text, col) in res.lines {
                if is_stderr_color(col) {
                    err_lines.push((text, col));
                } else {
                    if !next_buf.is_empty() {
                        next_buf.push('\n');
                    }
                    next_buf.push_str(&text);
                }
            }
            if !next_buf.is_empty() {
                next_buf.push('\n');
            }
            pipe_in = Some(next_buf);
        } else {
            final_lines = res.lines;
        }
    }

    let mut exit_code = if state.pipefail && pipefail_code != 0 {
        pipefail_code
    } else {
        last_code
    };
    if pipe.negated {
        exit_code = if exit_code == 0 { 1 } else { 0 };
    }

    err_lines.extend(final_lines);
    EvalOutput {
        lines: err_lines,
        exit_code,
        action,
    }
}

#[inline]
fn is_stderr_color(c: Color) -> bool {
    c == color::DOT_RED || (c.r >= 200 && c.g <= 110 && c.b <= 110)
}

fn eval_command(
    term: &mut TerminalState,
    cmd: &Command,
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    let redirs = match cmd {
        Command::Simple { redirs, .. }
        | Command::If { redirs, .. }
        | Command::For { redirs, .. }
        | Command::While { redirs, .. }
        | Command::Case { redirs, .. } => redirs,
    };

    // Resolve input redirections (`< file` or `<<< word`)
    let mut effective_stdin: Option<String> = stdin.map(String::from);
    for r in redirs {
        match r.kind {
            RedirKind::In => {
                let target = expand_single_word(term, &r.target, summary, state, false);
                let Some(text) = read_vfs_text(term, &target) else {
                    return EvalOutput::err(format!("{}: No such file or directory", target), 1);
                };
                effective_stdin = Some(text);
            }
            RedirKind::HereStr => {
                let mut val = expand_single_word(term, &r.target, summary, state, false);
                val.push('\n');
                effective_stdin = Some(val);
            }
            _ => {}
        }
    }

    let mut res = match cmd {
        Command::Simple { words, .. } => {
            eval_simple(term, words, effective_stdin.as_deref(), summary, state)
        }
        Command::If {
            branches,
            else_body,
            ..
        } => eval_if(
            term,
            branches,
            else_body.as_ref(),
            effective_stdin.as_deref(),
            summary,
            state,
        ),
        Command::For {
            var,
            items,
            has_in,
            body,
            ..
        } => eval_for(
            term,
            var,
            items,
            *has_in,
            body,
            effective_stdin.as_deref(),
            summary,
            state,
        ),
        Command::While {
            until, cond, body, ..
        } => eval_while(
            term,
            *until,
            cond,
            body,
            effective_stdin.as_deref(),
            summary,
            state,
        ),
        Command::Case { word, arms, .. } => {
            eval_case(term, word, arms, effective_stdin.as_deref(), summary, state)
        }
    };

    apply_output_redirs(term, redirs, &mut res, summary, state);
    res
}

fn apply_output_redirs(
    term: &mut TerminalState,
    redirs: &[Redir],
    res: &mut EvalOutput,
    summary: &BootSummary,
    state: &mut ExecState,
) {
    if redirs.is_empty() {
        return;
    }
    let mut stdout_file: Option<(bool, String)> = None;
    let mut stderr_file: Option<(bool, String)> = None;
    let mut err_to_out = false;
    let mut out_to_err = false;
    let mut both_file: Option<(bool, String)> = None;

    for r in redirs {
        match r.kind {
            RedirKind::Out(1) => {
                let p = expand_single_word(term, &r.target, summary, state, false);
                stdout_file = Some((false, p));
            }
            RedirKind::Append(1) => {
                let p = expand_single_word(term, &r.target, summary, state, false);
                stdout_file = Some((true, p));
            }
            RedirKind::Out(2) => {
                let p = expand_single_word(term, &r.target, summary, state, false);
                stderr_file = Some((false, p));
            }
            RedirKind::Append(2) => {
                let p = expand_single_word(term, &r.target, summary, state, false);
                stderr_file = Some((true, p));
            }
            RedirKind::BothOut => {
                let p = expand_single_word(term, &r.target, summary, state, false);
                both_file = Some((false, p));
            }
            RedirKind::BothAppend => {
                let p = expand_single_word(term, &r.target, summary, state, false);
                both_file = Some((true, p));
            }
            RedirKind::ErrToOut => {
                err_to_out = true;
            }
            RedirKind::OutToErr => {
                out_to_err = true;
            }
            _ => {}
        }
    }

    if let Some((append, path)) = both_file {
        let payload = join_lines_nl(&res.lines);
        res.lines.clear();
        if let Err(e) = write_vfs_output(term, &path, payload.as_bytes(), append) {
            res.lines.push((format!("{}: {}", path, e), color::DOT_RED));
            res.exit_code = 1;
        }
        return;
    }

    if err_to_out {
        for (_, col) in &mut res.lines {
            if is_stderr_color(*col) {
                *col = color::TEXT_PRIMARY;
            }
        }
    } else if out_to_err {
        for (_, col) in &mut res.lines {
            if !is_stderr_color(*col) {
                *col = color::DOT_RED;
            }
        }
    }

    if let Some((append, path)) = stderr_file {
        let mut kept = Vec::new();
        let mut err_buf = Vec::new();
        for item in core::mem::take(&mut res.lines) {
            if is_stderr_color(item.1) {
                err_buf.push(item);
            } else {
                kept.push(item);
            }
        }
        res.lines = kept;
        let payload = join_lines_nl(&err_buf);
        if let Err(e) = write_vfs_output(term, &path, payload.as_bytes(), append) {
            res.lines.push((format!("{}: {}", path, e), color::DOT_RED));
            res.exit_code = 1;
        }
    }

    if let Some((append, path)) = stdout_file {
        let mut kept = Vec::new();
        let mut out_buf = Vec::new();
        for item in core::mem::take(&mut res.lines) {
            if is_stderr_color(item.1) {
                kept.push(item);
            } else {
                out_buf.push(item);
            }
        }
        res.lines = kept;
        let payload = join_lines_nl(&out_buf);
        if let Err(e) = write_vfs_output(term, &path, payload.as_bytes(), append) {
            res.lines.push((format!("{}: {}", path, e), color::DOT_RED));
            res.exit_code = 1;
        }
    }
}

fn join_lines_nl(lines: &ShellOut) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut s = String::new();
    for (text, _) in lines {
        s.push_str(text);
        s.push('\n');
    }
    s
}

fn eval_simple(
    term: &mut TerminalState,
    raw_words: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    if raw_words.is_empty() {
        return EvalOutput::empty(0);
    }

    // Separate leading `VAR=VAL` assignments from command words
    let mut assign_count = 0usize;
    while assign_count < raw_words.len() && is_assignment_word(&raw_words[assign_count]) {
        assign_count += 1;
    }

    // Pure variable assignment (`VAR=val [VAR2=val2 ...]`)
    if assign_count == raw_words.len() {
        let mut last_code = 0i32;
        for w in raw_words {
            if let Some((k, raw_v)) = w.split_once('=') {
                state.last_subst_code = None;
                let val = expand_single_word(term, raw_v, summary, state, false);
                term.env.insert(String::from(k), val);
                if let Some(sc) = state.last_subst_code {
                    last_code = sc;
                }
            }
        }
        return EvalOutput::empty(last_code);
    }

    // Check alias expansion on unquoted command word (depth-capped, loop-safe)
    let cmd_raw = &raw_words[assign_count];
    if !has_quotes_or_escape(cmd_raw) && state.alias_stack.len() < MAX_ALIAS_DEPTH {
        if let Some(alias_val) = term.aliases.get(cmd_raw.as_str()).cloned() {
            if !state.alias_stack.iter().any(|a| a == cmd_raw) {
                // Save prefix env assignments if any, apply temporarily, re-evaluate expanded alias
                let saved = apply_temp_assignments(term, &raw_words[..assign_count], summary, state);
                let mut rebuilt = alias_val;
                for rest_w in &raw_words[assign_count + 1..] {
                    rebuilt.push(' ');
                    rebuilt.push_str(rest_w);
                }
                state.alias_stack.push(cmd_raw.clone());
                let res = eval_source(term, &rebuilt, stdin, summary, state);
                state.alias_stack.pop();
                restore_temp_assignments(term, saved);
                return res;
            }
        }
    }

    // Prefix assignments (`VAR=val cmd ...`)
    let saved_env = apply_temp_assignments(term, &raw_words[..assign_count], summary, state);

    // Expand command + arguments (brace, tilde, vars, arith, cmd subst, word split, glob)
    let cmd_words = &raw_words[assign_count..];
    // For `[[ ... ]]`, suppress filename globbing inside conditional so `[[ hello == h*o ]]` keeps `h*o`!
    let suppress_glob = cmd_words.first().map(|s| s.as_str()) == Some("[[");
    let mut expanded: Vec<String> = Vec::new();
    for w in cmd_words {
        let parts = expand_word_full(term, w, summary, state, !suppress_glob);
        expanded.extend(parts);
    }

    let res = if expanded.is_empty() {
        EvalOutput::empty(0)
    } else {
        let prog = expanded[0].as_str();
        let args = &expanded[1..];
        dispatch_command_inner(term, prog, args, stdin, summary, state, false, false)
    };

    restore_temp_assignments(term, saved_env);
    res
}

fn apply_temp_assignments(
    term: &mut TerminalState,
    assigns: &[String],
    summary: &BootSummary,
    state: &mut ExecState,
) -> Vec<(String, Option<String>)> {
    let mut saved = Vec::new();
    for w in assigns {
        if let Some((k, raw_v)) = w.split_once('=') {
            let val = expand_single_word(term, raw_v, summary, state, false);
            let prev = term.env.insert(String::from(k), val);
            saved.push((String::from(k), prev));
        }
    }
    saved
}

fn restore_temp_assignments(term: &mut TerminalState, saved: Vec<(String, Option<String>)>) {
    for (k, prev) in saved.into_iter().rev() {
        match prev {
            Some(v) => {
                term.env.insert(k, v);
            }
            None => {
                term.env.remove(&k);
            }
        }
    }
}

fn eval_if(
    term: &mut TerminalState,
    branches: &[(List, List)],
    else_body: Option<&List>,
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    let mut lines = Vec::new();
    let mut action = ShellAction::None;
    let saved_errexit = state.errexit;

    for (cond, body) in branches {
        state.errexit = false;
        let c = eval_list(term, cond, stdin, summary, state);
        state.errexit = saved_errexit;
        lines.extend(c.lines);
        if c.action != ShellAction::None {
            action = c.action;
        }
        if state.flow != FlowControl::None {
            return EvalOutput {
                lines,
                exit_code: c.exit_code,
                action,
            };
        }
        if c.exit_code == 0 {
            let b = eval_list(term, body, stdin, summary, state);
            lines.extend(b.lines);
            if b.action != ShellAction::None {
                action = b.action;
            }
            return EvalOutput {
                lines,
                exit_code: b.exit_code,
                action,
            };
        }
    }

    if let Some(eb) = else_body {
        let b = eval_list(term, eb, stdin, summary, state);
        lines.extend(b.lines);
        if b.action != ShellAction::None {
            action = b.action;
        }
        return EvalOutput {
            lines,
            exit_code: b.exit_code,
            action,
        };
    }

    EvalOutput {
        lines,
        exit_code: 0,
        action,
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_for(
    term: &mut TerminalState,
    var: &str,
    raw_items: &[String],
    has_in: bool,
    body: &List,
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    let items: Vec<String> = if has_in {
        let mut acc = Vec::new();
        for w in raw_items {
            acc.extend(expand_word_full(term, w, summary, state, true));
        }
        acc
    } else {
        state.positional.clone()
    };

    let mut lines = Vec::new();
    let mut last_code = 0i32;
    let mut action = ShellAction::None;

    for item in items.into_iter().take(MAX_LOOP_ITERS) {
        term.env.insert(String::from(var), item);
        let r = eval_list(term, body, stdin, summary, state);
        lines.extend(r.lines);
        last_code = r.exit_code;
        if r.action != ShellAction::None {
            action = r.action;
        }
        match state.flow {
            FlowControl::None => {}
            FlowControl::Continue => {
                state.flow = FlowControl::None;
            }
            FlowControl::Break => {
                state.flow = FlowControl::None;
                break;
            }
            FlowControl::Return(_) | FlowControl::Exit(_) => break,
        }
    }

    EvalOutput {
        lines,
        exit_code: last_code,
        action,
    }
}

fn eval_while(
    term: &mut TerminalState,
    until: bool,
    cond: &List,
    body: &List,
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    let mut lines = Vec::new();
    let mut last_code = 0i32;
    let mut action = ShellAction::None;
    let saved_errexit = state.errexit;

    for _ in 0..MAX_LOOP_ITERS {
        state.errexit = false;
        let c = eval_list(term, cond, stdin, summary, state);
        state.errexit = saved_errexit;
        lines.extend(c.lines);
        if c.action != ShellAction::None {
            action = c.action;
        }
        if state.flow != FlowControl::None {
            break;
        }
        let keep_going = if until {
            c.exit_code != 0
        } else {
            c.exit_code == 0
        };
        if !keep_going {
            break;
        }
        let b = eval_list(term, body, stdin, summary, state);
        lines.extend(b.lines);
        last_code = b.exit_code;
        if b.action != ShellAction::None {
            action = b.action;
        }
        match state.flow {
            FlowControl::None => {}
            FlowControl::Continue => {
                state.flow = FlowControl::None;
            }
            FlowControl::Break => {
                state.flow = FlowControl::None;
                break;
            }
            FlowControl::Return(_) | FlowControl::Exit(_) => break,
        }
    }

    EvalOutput {
        lines,
        exit_code: last_code,
        action,
    }
}

fn eval_case(
    term: &mut TerminalState,
    raw_word: &str,
    arms: &[(Vec<String>, List)],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    let val = expand_single_word(term, raw_word, summary, state, false);
    for (patterns, body) in arms {
        let mut matched = false;
        for raw_pat in patterns {
            let pat = expand_single_word(term, raw_pat, summary, state, false);
            if pat == "*" || glob_match(&pat, &val) {
                matched = true;
                break;
            }
        }
        if matched {
            return eval_list(term, body, stdin, summary, state);
        }
    }
    EvalOutput::empty(0)
}

// ---------------------------------------------------------------------------
// Word Expansion: Brace, Tilde, Parameter, Arithmetic, Command Subst, Glob
// ---------------------------------------------------------------------------

fn expand_single_word(
    term: &mut TerminalState,
    raw: &str,
    summary: &BootSummary,
    state: &mut ExecState,
    allow_glob: bool,
) -> String {
    let tilde_word = expand_tilde(term, raw);
    let parts = expand_chars(term, &tilde_word, summary, state);
    let plain: String = parts.iter().map(|(c, _)| *c).collect();
    if allow_glob && has_unquoted_glob(&parts) {
        let matches = expand_glob_vfs(term, &parts);
        if let Some(first) = matches.into_iter().next() {
            return first;
        }
    }
    plain
}

fn expand_word_full(
    term: &mut TerminalState,
    raw: &str,
    summary: &BootSummary,
    state: &mut ExecState,
    allow_glob: bool,
) -> Vec<String> {
    // Special case: exact `"$@"` expands to individual positional params (or empty if `$# == 0`)
    if raw == "\"$@\"" {
        return state.positional.clone();
    }

    let braced = expand_braces(raw, 0);
    let mut out = Vec::new();
    for bword in braced {
        let tilde_word = expand_tilde(term, &bword);
        let parts = expand_chars(term, &tilde_word, summary, state);
        let had_quotes = has_quotes_or_escape(&tilde_word);
        if parts.is_empty() {
            if had_quotes {
                out.push(String::new());
            }
            continue;
        }

        // Split unquoted whitespace produced by unquoted `$VAR` / `$(cmd)` when appropriate
        let chunks = split_unquoted_ifs(&parts);
        for chunk in chunks {
            if allow_glob && has_unquoted_glob(&chunk) {
                let matches = expand_glob_vfs(term, &chunk);
                if !matches.is_empty() {
                    out.extend(matches);
                    continue;
                }
            }
            let s: String = chunk.into_iter().map(|(c, _)| c).collect();
            out.push(s);
        }
    }
    out
}

fn split_unquoted_ifs(parts: &[(char, bool)]) -> Vec<Vec<(char, bool)>> {
    // Only split if there is unquoted whitespace (which can only come from unquoted expansions,
    // since the lexer already split literal unquoted spaces into separate words).
    if !parts.iter().any(|&(c, q)| !q && c.is_ascii_whitespace()) {
        return vec![parts.to_vec()];
    }
    let mut groups = Vec::new();
    let mut cur = Vec::new();
    for &(c, q) in parts {
        if !q && c.is_ascii_whitespace() {
            if !cur.is_empty() {
                groups.push(core::mem::take(&mut cur));
            }
        } else {
            cur.push((c, q));
        }
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    groups
}

fn expand_braces(word: &str, depth: usize) -> Vec<String> {
    if depth >= MAX_BRACE_DEPTH {
        return vec![String::from(word)];
    }
    let bytes = word.as_bytes();
    let len = bytes.len();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'\\' && !in_single {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double && b == b'{' {
            // Skip parameter expansion `${...}`
            if i > 0 && bytes[i - 1] == b'$' {
                i += 1;
                continue;
            }
            if let Some(close) = find_matching_brace(word, i) {
                let inner = &word[i + 1..close];
                if let Some(alts) = parse_brace_body(inner) {
                    let prefix = &word[..i];
                    let suffix = &word[close + 1..];
                    let mut results = Vec::new();
                    for alt in alts {
                        let combined = format!("{}{}{}", prefix, alt, suffix);
                        for sub in expand_braces(&combined, depth + 1) {
                            results.push(sub);
                            if results.len() >= MAX_BRACE_EXPAND {
                                return results;
                            }
                        }
                    }
                    return results;
                }
            }
        }
        i += 1;
    }

    vec![String::from(word)]
}

fn find_matching_brace(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && !in_single {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double {
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_brace_body(inner: &str) -> Option<Vec<String>> {
    // 1. Comma list at top level: `{a,b,c}`
    let bytes = inner.as_bytes();
    let mut depth = 0usize;
    let mut commas = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => commas.push(i),
            _ => {}
        }
        i += 1;
    }
    if !commas.is_empty() {
        let mut out = Vec::new();
        let mut start = 0usize;
        for cpos in commas {
            out.push(String::from(&inner[start..cpos]));
            start = cpos + 1;
        }
        out.push(String::from(&inner[start..]));
        return Some(out);
    }

    // 2. Integer or single-char range: `{1..5}` or `{5..1}` or `{1..10..2}` or `{a..e}`
    if let Some((a_str, rest)) = inner.split_once("..") {
        let (b_str, step_opt) = match rest.split_once("..") {
            Some((b, st)) => (b, Some(st)),
            None => (rest, None),
        };
        if let (Ok(start), Ok(end)) = (a_str.parse::<i64>(), b_str.parse::<i64>()) {
            let step = step_opt
                .and_then(|s| s.parse::<i64>().ok())
                .map(|s| s.abs())
                .unwrap_or(1)
                .max(1);
            let mut out = Vec::new();
            let mut cur = start;
            if start <= end {
                while cur <= end && out.len() < MAX_BRACE_EXPAND {
                    out.push(format!("{}", cur));
                    match cur.checked_add(step) {
                        Some(n) => cur = n,
                        None => break,
                    }
                }
            } else {
                while cur >= end && out.len() < MAX_BRACE_EXPAND {
                    out.push(format!("{}", cur));
                    match cur.checked_sub(step) {
                        Some(n) => cur = n,
                        None => break,
                    }
                }
            }
            return Some(out);
        }
        if a_str.len() == 1 && b_str.len() == 1 && step_opt.is_none() {
            let ca = a_str.as_bytes()[0];
            let cb = b_str.as_bytes()[0];
            if ca.is_ascii_alphabetic() && cb.is_ascii_alphabetic() {
                let mut out = Vec::new();
                if ca <= cb {
                    for c in ca..=cb {
                        out.push(String::from(c as char));
                        if out.len() >= MAX_BRACE_EXPAND {
                            break;
                        }
                    }
                } else {
                    for c in (cb..=ca).rev() {
                        out.push(String::from(c as char));
                        if out.len() >= MAX_BRACE_EXPAND {
                            break;
                        }
                    }
                }
                return Some(out);
            }
        }
    }

    None
}

fn expand_tilde(term: &TerminalState, word: &str) -> String {
    if word == "~" {
        return quote_literal(home_dir(term));
    }
    if let Some(rest) = word.strip_prefix("~/") {
        let h = home_dir(term).trim_end_matches('/');
        return format!("{}/{}", quote_literal(h), rest);
    }
    String::from(word)
}

fn quote_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn expand_chars(
    term: &mut TerminalState,
    word: &str,
    summary: &BootSummary,
    state: &mut ExecState,
) -> Vec<(char, bool)> {
    let bytes = word.as_bytes();
    let len = bytes.len();
    let mut out: Vec<(char, bool)> = Vec::new();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < len {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
                i += 1;
            } else if let Some(ch) = word[i..].chars().next() {
                out.push((ch, true));
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }

        if in_double {
            if b == b'"' {
                in_double = false;
                i += 1;
                continue;
            }
            if b == b'\\' && i + 1 < len {
                let next = bytes[i + 1];
                if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                    out.push((next as char, true));
                    i += 2;
                } else {
                    out.push(('\\', true));
                    i += 1;
                }
                continue;
            }
            if b == b'$' {
                let expanded = expand_dollar(term, word, &mut i, summary, state);
                for ch in expanded.chars() {
                    out.push((ch, true));
                }
                continue;
            }
            if b == b'`' {
                let expanded = expand_backtick(term, word, &mut i, summary, state);
                for ch in expanded.chars() {
                    out.push((ch, true));
                }
                continue;
            }
            if let Some(ch) = word[i..].chars().next() {
                out.push((ch, true));
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }

        // Unquoted context
        if b == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if b == b'\\' {
            i += 1;
            if i < len {
                if let Some(ch) = word[i..].chars().next() {
                    out.push((ch, true));
                    i += ch.len_utf8();
                }
            }
            continue;
        }
        if b == b'$' {
            let expanded = expand_dollar(term, word, &mut i, summary, state);
            for ch in expanded.chars() {
                out.push((ch, false));
            }
            continue;
        }
        if b == b'`' {
            let expanded = expand_backtick(term, word, &mut i, summary, state);
            for ch in expanded.chars() {
                out.push((ch, false));
            }
            continue;
        }
        if let Some(ch) = word[i..].chars().next() {
            out.push((ch, false));
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn expand_dollar(
    term: &mut TerminalState,
    word: &str,
    idx: &mut usize,
    summary: &BootSummary,
    state: &mut ExecState,
) -> String {
    let bytes = word.as_bytes();
    let len = bytes.len();
    if *idx + 1 >= len {
        *idx += 1;
        return String::from("$");
    }

    // `$((expr))` arithmetic expansion
    if *idx + 2 < len && bytes[*idx + 1] == b'(' && bytes[*idx + 2] == b'(' {
        let expr_start = *idx + 3;
        let mut p = expr_start;
        let mut depth = 0usize;
        while p < len {
            if bytes[p] == b')' && depth == 0 && p + 1 < len && bytes[p + 1] == b')' {
                let raw_expr = &word[expr_start..p];
                *idx = p + 2;
                let expanded_expr = expand_arith_vars(term, raw_expr, summary, state);
                return match eval_arith(&expanded_expr, term, state) {
                    Ok(v) => format!("{}", v),
                    Err(_) => String::from("0"),
                };
            }
            if bytes[p] == b'(' {
                depth += 1;
            } else if bytes[p] == b')' && depth > 0 {
                depth -= 1;
            }
            p += 1;
        }
        *idx = len;
        return String::from("0");
    }

    // `$(cmd)` command substitution
    if bytes[*idx + 1] == b'(' {
        let mut raw_buf = String::new();
        scan_dollar_paren(word, idx, &mut raw_buf);
        let inner = raw_buf
            .strip_prefix("$(")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or("");
        return run_cmd_subst(term, inner, summary, state);
    }

    // `${...}` parameter expansion
    if bytes[*idx + 1] == b'{' {
        let mut raw_buf = String::new();
        scan_dollar_brace(word, idx, &mut raw_buf);
        let inner = raw_buf
            .strip_prefix("${")
            .and_then(|s| s.strip_suffix('}'))
            .unwrap_or("");
        return eval_brace_param(term, inner, summary, state);
    }

    // Special parameters: `$?`, `$$`, `$#`, `$@`, `$*`, `$0`..`$9`
    let next = bytes[*idx + 1];
    match next {
        b'?' => {
            *idx += 2;
            return format!("{}", term.last_exit_code);
        }
        b'$' => {
            *idx += 2;
            return String::from("1");
        }
        b'#' => {
            *idx += 2;
            return format!("{}", state.positional.len());
        }
        b'@' | b'*' => {
            *idx += 2;
            return state.positional.join(" ");
        }
        b'0'..=b'9' => {
            *idx += 2;
            let n = (next - b'0') as usize;
            return lookup_special_var(term, state, n);
        }
        _ => {}
    }

    // Regular `$VAR`
    if next.is_ascii_alphabetic() || next == b'_' {
        let start = *idx + 1;
        let mut end = start;
        while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        let name = &word[start..end];
        *idx = end;
        return lookup_var(term, state, name).unwrap_or_default();
    }

    *idx += 1;
    String::from("$")
}

fn expand_backtick(
    term: &mut TerminalState,
    word: &str,
    idx: &mut usize,
    summary: &BootSummary,
    state: &mut ExecState,
) -> String {
    let mut raw_buf = String::new();
    scan_backtick(word, idx, &mut raw_buf);
    let inner = raw_buf
        .strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .unwrap_or("");
    let unescaped = inner.replace("\\`", "`").replace("\\$", "$").replace("\\\\", "\\");
    run_cmd_subst(term, &unescaped, summary, state)
}

fn run_cmd_subst(
    term: &mut TerminalState,
    cmd_src: &str,
    summary: &BootSummary,
    state: &mut ExecState,
) -> String {
    if state.subst_depth >= MAX_CMD_SUBST_DEPTH {
        return String::new();
    }
    let mut sub_state = ExecState {
        positional: state.positional.clone(),
        arg0: state.arg0.clone(),
        eval_depth: state.eval_depth,
        subst_depth: state.subst_depth + 1,
        errexit: false,
        nounset: state.nounset,
        pipefail: state.pipefail,
        flow: FlowControl::None,
        script_mode: cmd_src.contains('\n'),
        alias_stack: Vec::new(),
        last_subst_code: None,
    };
    let res = eval_source(term, cmd_src, None, summary, &mut sub_state);
    term.set_exit_code(res.exit_code);
    state.last_subst_code = Some(res.exit_code);
    let stdout_parts: Vec<&str> = res
        .lines
        .iter()
        .filter(|(_, col)| !is_stderr_color(*col))
        .map(|(s, _)| s.trim_end_matches(&['\r', '\n'][..]))
        .collect();
    stdout_parts.join(" ")
}

fn eval_brace_param(
    term: &mut TerminalState,
    inner: &str,
    summary: &BootSummary,
    state: &mut ExecState,
) -> String {
    if inner.is_empty() {
        return String::new();
    }
    // `${#VAR}` length expansion
    if let Some(name) = inner.strip_prefix('#') {
        if name == "@" || name == "*" {
            return format!("{}", state.positional.len());
        }
        let val = lookup_var(term, state, name).unwrap_or_default();
        return format!("{}", val.chars().count());
    }

    // Find operator position (`:-`, `:+`, `:=`, `-`, `+`, `#`, `##`, `%`, `%%`)
    let bytes = inner.as_bytes();
    let mut name_end = 0usize;
    if bytes[0] == b'?' || bytes[0] == b'$' || bytes[0] == b'@' || bytes[0] == b'*' {
        name_end = 1;
    } else if bytes[0].is_ascii_digit() {
        while name_end < bytes.len() && bytes[name_end].is_ascii_digit() {
            name_end += 1;
        }
    } else {
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'_')
        {
            name_end += 1;
        }
    }

    let name = &inner[..name_end];
    let rest = &inner[name_end..];
    let val_opt = lookup_var(term, state, name);

    if rest.is_empty() {
        return val_opt.unwrap_or_default();
    }
    if let Some(def) = rest.strip_prefix(":-") {
        return match val_opt {
            Some(v) if !v.is_empty() => v,
            _ => expand_single_word(term, def, summary, state, false),
        };
    }
    if let Some(def) = rest.strip_prefix('-') {
        return match val_opt {
            Some(v) => v,
            None => expand_single_word(term, def, summary, state, false),
        };
    }
    if let Some(alt) = rest.strip_prefix(":+") {
        return match val_opt {
            Some(v) if !v.is_empty() => expand_single_word(term, alt, summary, state, false),
            _ => String::new(),
        };
    }
    if let Some(alt) = rest.strip_prefix('+') {
        return match val_opt {
            Some(_) => expand_single_word(term, alt, summary, state, false),
            None => String::new(),
        };
    }
    if let Some(def) = rest.strip_prefix(":=") {
        return match val_opt {
            Some(v) if !v.is_empty() => v,
            _ => {
                let ev = expand_single_word(term, def, summary, state, false);
                if is_valid_ident(name) {
                    term.env.insert(String::from(name), ev.clone());
                }
                ev
            }
        };
    }
    if let Some(pat) = rest.strip_prefix("##") {
        let v = val_opt.unwrap_or_default();
        let p = expand_single_word(term, pat, summary, state, false);
        return strip_prefix_glob(&v, &p, true);
    }
    if let Some(pat) = rest.strip_prefix('#') {
        let v = val_opt.unwrap_or_default();
        let p = expand_single_word(term, pat, summary, state, false);
        return strip_prefix_glob(&v, &p, false);
    }
    if let Some(pat) = rest.strip_prefix("%%") {
        let v = val_opt.unwrap_or_default();
        let p = expand_single_word(term, pat, summary, state, false);
        return strip_suffix_glob(&v, &p, true);
    }
    if let Some(pat) = rest.strip_prefix('%') {
        let v = val_opt.unwrap_or_default();
        let p = expand_single_word(term, pat, summary, state, false);
        return strip_suffix_glob(&v, &p, false);
    }

    val_opt.unwrap_or_default()
}

fn strip_prefix_glob(val: &str, pat: &str, greedy: bool) -> String {
    let indices: Vec<usize> = val.char_indices().map(|(i, _)| i).chain(core::iter::once(val.len())).collect();
    if greedy {
        for &end in indices.iter().rev() {
            if glob_match(pat, &val[..end]) {
                return String::from(&val[end..]);
            }
        }
    } else {
        for &end in &indices {
            if glob_match(pat, &val[..end]) {
                return String::from(&val[end..]);
            }
        }
    }
    String::from(val)
}

fn strip_suffix_glob(val: &str, pat: &str, greedy: bool) -> String {
    let indices: Vec<usize> = val.char_indices().map(|(i, _)| i).chain(core::iter::once(val.len())).collect();
    if greedy {
        for &start in &indices {
            if glob_match(pat, &val[start..]) {
                return String::from(&val[..start]);
            }
        }
    } else {
        for &start in indices.iter().rev() {
            if glob_match(pat, &val[start..]) {
                return String::from(&val[..start]);
            }
        }
    }
    String::from(val)
}

fn lookup_special_var(term: &TerminalState, state: &ExecState, n: usize) -> String {
    let _ = term;
    if n == 0 {
        state.arg0.clone()
    } else {
        state.positional.get(n - 1).cloned().unwrap_or_default()
    }
}

fn lookup_var(term: &TerminalState, state: &ExecState, name: &str) -> Option<String> {
    match name {
        "?" => Some(format!("{}", term.last_exit_code)),
        "$" => Some(String::from("1")),
        "#" => Some(format!("{}", state.positional.len())),
        "@" | "*" => Some(state.positional.join(" ")),
        "PWD" => Some(term.cwd.clone()),
        "OLDPWD" => Some(term.prev_cwd.clone()),
        "HOME" => Some(String::from(home_dir(term))),
        "USER" => term
            .env
            .get("USER")
            .cloned()
            .or_else(|| Some(auth::current_user().username)),
        _ => {
            if let Ok(n) = name.parse::<usize>() {
                if n == 0 {
                    return Some(state.arg0.clone());
                }
                return state.positional.get(n - 1).cloned();
            }
            term.env.get(name).cloned()
        }
    }
}

fn has_unquoted_glob(parts: &[(char, bool)]) -> bool {
    parts
        .iter()
        .any(|&(ch, quoted)| !quoted && matches!(ch, '*' | '?' | '['))
}

fn expand_glob_vfs(term: &TerminalState, parts: &[(char, bool)]) -> Vec<String> {
    // Build pattern string preserving backslash escapes for quoted wildcards
    let mut pattern = String::new();
    let mut plain = String::new();
    for &(ch, quoted) in parts {
        plain.push(ch);
        if quoted && matches!(ch, '*' | '?' | '[' | ']' | '\\') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }

    let all_paths = collect_all_vfs_paths(term);
    let mut matches: Vec<String> = Vec::new();

    if plain.starts_with('/') {
        let pat_segs: Vec<&str> = pattern.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).collect();
        for abs in &all_paths {
            let path_segs: Vec<&str> = abs.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).collect();
            if pat_segs.len() != path_segs.len() {
                continue;
            }
            let ok = pat_segs
                .iter()
                .zip(path_segs.iter())
                .all(|(ps, ts)| {
                    if ts.starts_with('.') && !ps.starts_with('.') {
                        false
                    } else {
                        glob_match(ps, ts)
                    }
                });
            if ok {
                matches.push(abs.clone());
            }
        }
    } else if let Some((dir_part, leaf_pat)) = pattern.rsplit_once('/') {
        let plain_dir = plain.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        let dir_abs = resolve_term_path(term, if plain_dir.is_empty() { "." } else { plain_dir });
        let prefix = if dir_abs == "/" {
            String::from("/")
        } else {
            format!("{}/", dir_abs)
        };
        for abs in &all_paths {
            if let Some(rest) = abs.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    if rest.starts_with('.') && !leaf_pat.starts_with('.') {
                        continue;
                    }
                    if glob_match(leaf_pat, rest) {
                        let shown = if dir_part.is_empty() {
                            format!("/{}", rest)
                        } else {
                            format!("{}/{}", plain_dir, rest)
                        };
                        matches.push(shown);
                    }
                }
            }
        }
    } else {
        // Match basenames inside `term.cwd`
        let prefix = if term.cwd == "/" {
            String::from("/")
        } else {
            format!("{}/", term.cwd.trim_end_matches('/'))
        };
        for abs in &all_paths {
            if let Some(rest) = abs.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    if rest.starts_with('.') && !pattern.starts_with('.') {
                        continue;
                    }
                    if glob_match(&pattern, rest) {
                        matches.push(String::from(rest));
                    }
                }
            }
        }
    }

    matches.sort();
    matches.dedup();
    matches
}

fn collect_all_vfs_paths(term: &TerminalState) -> Vec<String> {
    let _ = term;
    let mut out = Vec::new();
    for d in fs::list_dirs() {
        let p = if d.starts_with('/') {
            d
        } else {
            format!("/{}", d)
        };
        if !out.contains(&p) {
            out.push(p);
        }
    }
    for e in fs::list() {
        let p = format!("/{}", e.name.trim_start_matches('/'));
        if !out.contains(&p) {
            out.push(p);
        }
    }
    if fs::is_disk_mounted() {
        if !out.iter().any(|x| x == "/disk") {
            out.push(String::from("/disk"));
        }
        for e in fs::list_disk() {
            let p = format!("/{}", e.name.trim_start_matches('/'));
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    if fs::is_usb_mounted() {
        if !out.iter().any(|x| x == "/usb") {
            out.push(String::from("/usb"));
        }
        for e in fs::list_usb() {
            let p = format!("/{}", e.name.trim_start_matches('/'));
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    if fs::is_ext4_mounted() {
        if !out.iter().any(|x| x == "/ext4") {
            out.push(String::from("/ext4"));
        }
        for e in fs::list_ext4() {
            let p = format!("/{}", e.name.trim_start_matches('/'));
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    for vdir in ["/proc", "/sys", "/dev"] {
        if !out.iter().any(|x| x == vdir) {
            out.push(String::from(vdir));
        }
        if let Some(entries) = fs::procfs::list_dir(vdir) {
            for ent in entries {
                let clean = ent.trim_end_matches('/');
                let p = format!("{}/{}", vdir, clean);
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Pure-Integer `$((expr))` Recursive-Descent Arithmetic Evaluator
// ---------------------------------------------------------------------------

fn expand_arith_vars(
    term: &mut TerminalState,
    raw: &str,
    summary: &BootSummary,
    state: &mut ExecState,
) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            out.push_str(&expand_dollar(term, raw, &mut i, summary, state));
        } else if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

struct ArithParser<'a> {
    src: &'a [u8],
    pos: usize,
    depth: usize,
    term: &'a TerminalState,
    state: &'a ExecState,
}

fn eval_arith(expr: &str, term: &TerminalState, state: &ExecState) -> Result<i64, &'static str> {
    let mut p = ArithParser {
        src: expr.as_bytes(),
        pos: 0,
        depth: 0,
        term,
        state,
    };
    p.skip_ws();
    if p.pos >= p.src.len() {
        return Ok(0);
    }
    p.parse_ternary()
}

impl<'a> ArithParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn eat(&mut self, pat: &[u8]) -> bool {
        self.skip_ws();
        if self.src[self.pos..].starts_with(pat) {
            self.pos += pat.len();
            true
        } else {
            false
        }
    }

    fn peek_byte(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }

    fn parse_ternary(&mut self) -> Result<i64, &'static str> {
        let cond = self.parse_log_or()?;
        if self.eat(b"?") {
            let tval = self.parse_ternary()?;
            if !self.eat(b":") {
                return Err("missing ':' in ternary");
            }
            let fval = self.parse_ternary()?;
            Ok(if cond != 0 { tval } else { fval })
        } else {
            Ok(cond)
        }
    }

    fn parse_log_or(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_log_and()?;
        while self.eat(b"||") {
            let rhs = self.parse_log_and()?;
            lhs = if lhs != 0 || rhs != 0 { 1 } else { 0 };
        }
        Ok(lhs)
    }

    fn parse_log_and(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_bit_or()?;
        while self.eat(b"&&") {
            let rhs = self.parse_bit_or()?;
            lhs = if lhs != 0 && rhs != 0 { 1 } else { 0 };
        }
        Ok(lhs)
    }

    fn parse_bit_or(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_bit_xor()?;
        loop {
            self.skip_ws();
            if self.pos < self.src.len()
                && self.src[self.pos] == b'|'
                && self.src.get(self.pos + 1) != Some(&b'|')
            {
                self.pos += 1;
                let rhs = self.parse_bit_xor()?;
                lhs |= rhs;
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_bit_xor(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_bit_and()?;
        while self.eat(b"^") {
            let rhs = self.parse_bit_and()?;
            lhs ^= rhs;
        }
        Ok(lhs)
    }

    fn parse_bit_and(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_equality()?;
        loop {
            self.skip_ws();
            if self.pos < self.src.len()
                && self.src[self.pos] == b'&'
                && self.src.get(self.pos + 1) != Some(&b'&')
            {
                self.pos += 1;
                let rhs = self.parse_equality()?;
                lhs &= rhs;
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_equality(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_relational()?;
        loop {
            if self.eat(b"==") {
                let rhs = self.parse_relational()?;
                lhs = if lhs == rhs { 1 } else { 0 };
            } else if self.eat(b"!=") {
                let rhs = self.parse_relational()?;
                lhs = if lhs != rhs { 1 } else { 0 };
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_relational(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_shift()?;
        loop {
            if self.eat(b"<=") {
                let rhs = self.parse_shift()?;
                lhs = if lhs <= rhs { 1 } else { 0 };
            } else if self.eat(b">=") {
                let rhs = self.parse_shift()?;
                lhs = if lhs >= rhs { 1 } else { 0 };
            } else {
                self.skip_ws();
                if self.pos < self.src.len()
                    && self.src[self.pos] == b'<'
                    && self.src.get(self.pos + 1) != Some(&b'<')
                {
                    self.pos += 1;
                    let rhs = self.parse_shift()?;
                    lhs = if lhs < rhs { 1 } else { 0 };
                } else if self.pos < self.src.len()
                    && self.src[self.pos] == b'>'
                    && self.src.get(self.pos + 1) != Some(&b'>')
                {
                    self.pos += 1;
                    let rhs = self.parse_shift()?;
                    lhs = if lhs > rhs { 1 } else { 0 };
                } else {
                    break;
                }
            }
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_add()?;
        loop {
            if self.eat(b"<<") {
                let rhs = self.parse_add()?;
                let sh = (rhs & 63) as u32;
                lhs = lhs.wrapping_shl(sh);
            } else if self.eat(b">>") {
                let rhs = self.parse_add()?;
                let sh = (rhs & 63) as u32;
                lhs = lhs.wrapping_shr(sh);
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_mul()?;
        loop {
            if self.eat(b"+") {
                let rhs = self.parse_mul()?;
                lhs = lhs.wrapping_add(rhs);
            } else if self.eat(b"-") {
                let rhs = self.parse_mul()?;
                lhs = lhs.wrapping_sub(rhs);
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_power()?;
        loop {
            self.skip_ws();
            if self.pos < self.src.len()
                && self.src[self.pos] == b'*'
                && self.src.get(self.pos + 1) != Some(&b'*')
            {
                self.pos += 1;
                let rhs = self.parse_power()?;
                lhs = lhs.wrapping_mul(rhs);
            } else if self.eat(b"/") {
                let rhs = self.parse_power()?;
                if rhs == 0 {
                    return Err("division by zero");
                }
                lhs = lhs.wrapping_div(rhs);
            } else if self.eat(b"%") {
                let rhs = self.parse_power()?;
                if rhs == 0 {
                    return Err("division by zero");
                }
                lhs = lhs.wrapping_rem(rhs);
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_power(&mut self) -> Result<i64, &'static str> {
        let base = self.parse_unary()?;
        if self.eat(b"**") {
            let exp = self.parse_power()?;
            if exp < 0 {
                return Ok(0);
            }
            let mut acc: i64 = 1;
            let mut b = base;
            let mut e = exp as u64;
            while e > 0 {
                if (e & 1) != 0 {
                    acc = acc.wrapping_mul(b);
                }
                e >>= 1;
                if e > 0 {
                    b = b.wrapping_mul(b);
                }
            }
            Ok(acc)
        } else {
            Ok(base)
        }
    }

    fn parse_unary(&mut self) -> Result<i64, &'static str> {
        if self.depth >= MAX_ARITH_DEPTH {
            return Err("arithmetic depth exceeded");
        }
        self.depth += 1;
        let res = match self.peek_byte() {
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(b'-') => {
                self.pos += 1;
                Ok(self.parse_unary()?.wrapping_neg())
            }
            Some(b'!') => {
                self.pos += 1;
                let v = self.parse_unary()?;
                Ok(if v == 0 { 1 } else { 0 })
            }
            Some(b'~') => {
                self.pos += 1;
                Ok(!self.parse_unary()?)
            }
            _ => self.parse_primary(),
        };
        self.depth -= 1;
        res
    }

    fn parse_primary(&mut self) -> Result<i64, &'static str> {
        self.skip_ws();
        if self.eat(b"(") {
            let v = self.parse_ternary()?;
            if !self.eat(b")") {
                return Err("missing closing ')'");
            }
            return Ok(v);
        }
        let Some(&b) = self.src.get(self.pos) else {
            return Err("unexpected end of expression");
        };
        if b.is_ascii_digit() {
            let start = self.pos;
            if b == b'0'
                && self.pos + 1 < self.src.len()
                && (self.src[self.pos + 1] == b'x' || self.src[self.pos + 1] == b'X')
            {
                self.pos += 2;
                let hstart = self.pos;
                while self.pos < self.src.len() && self.src[self.pos].is_ascii_hexdigit() {
                    self.pos += 1;
                }
                let s = core::str::from_utf8(&self.src[hstart..self.pos]).unwrap_or("0");
                return Ok(i64::from_str_radix(s, 16).unwrap_or(0));
            }
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            let s = core::str::from_utf8(&self.src[start..self.pos]).unwrap_or("0");
            if s.len() > 1 && s.starts_with('0') {
                return Ok(i64::from_str_radix(&s[1..], 8).unwrap_or(0));
            }
            return Ok(s.parse::<i64>().unwrap_or(0));
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = self.pos;
            while self.pos < self.src.len()
                && (self.src[self.pos].is_ascii_alphanumeric() || self.src[self.pos] == b'_')
            {
                self.pos += 1;
            }
            let name = core::str::from_utf8(&self.src[start..self.pos]).unwrap_or("");
            let val = lookup_var(self.term, self.state, name).unwrap_or_default();
            return Ok(val.trim().parse::<i64>().unwrap_or(0));
        }
        Err("unexpected token in arithmetic expression")
    }
}

// ---------------------------------------------------------------------------
// `test` / `[ ... ]` / `[[ ... ]]` Evaluator
// ---------------------------------------------------------------------------

fn builtin_test(term: &TerminalState, prog: &str, args: &[String]) -> EvalOutput {
    let extended = prog == "[[";
    let expr: &[String] = if prog == "[" {
        if args.last().map(|s| s.as_str()) != Some("]") {
            return EvalOutput::err(String::from("[: missing ']'"), 2);
        }
        &args[..args.len() - 1]
    } else if extended {
        if args.last().map(|s| s.as_str()) != Some("]]") {
            return EvalOutput::err(String::from("[[: missing ']]'"), 2);
        }
        &args[..args.len() - 1]
    } else {
        args
    };

    if expr.is_empty() {
        return EvalOutput::empty(1);
    }

    let mut pos = 0usize;
    match eval_test_or(term, expr, &mut pos, extended) {
        Ok(b) => EvalOutput::empty(if b { 0 } else { 1 }),
        Err(msg) => EvalOutput::err(format!("{}: {}", prog, msg), 2),
    }
}

fn eval_test_or(
    term: &TerminalState,
    toks: &[String],
    pos: &mut usize,
    ext: bool,
) -> Result<bool, &'static str> {
    let mut lhs = eval_test_and(term, toks, pos, ext)?;
    while *pos < toks.len() && (toks[*pos] == "-o" || toks[*pos] == "||") {
        *pos += 1;
        let rhs = eval_test_and(term, toks, pos, ext)?;
        lhs = lhs || rhs;
    }
    Ok(lhs)
}

fn eval_test_and(
    term: &TerminalState,
    toks: &[String],
    pos: &mut usize,
    ext: bool,
) -> Result<bool, &'static str> {
    let mut lhs = eval_test_not(term, toks, pos, ext)?;
    while *pos < toks.len() && (toks[*pos] == "-a" || toks[*pos] == "&&") {
        *pos += 1;
        let rhs = eval_test_not(term, toks, pos, ext)?;
        lhs = lhs && rhs;
    }
    Ok(lhs)
}

fn eval_test_not(
    term: &TerminalState,
    toks: &[String],
    pos: &mut usize,
    ext: bool,
) -> Result<bool, &'static str> {
    if *pos < toks.len() && toks[*pos] == "!" {
        *pos += 1;
        return Ok(!eval_test_not(term, toks, pos, ext)?);
    }
    eval_test_primary(term, toks, pos, ext)
}

fn eval_test_primary(
    term: &TerminalState,
    toks: &[String],
    pos: &mut usize,
    ext: bool,
) -> Result<bool, &'static str> {
    if *pos >= toks.len() {
        return Ok(false);
    }
    if toks[*pos] == "(" {
        *pos += 1;
        let v = eval_test_or(term, toks, pos, ext)?;
        if *pos >= toks.len() || toks[*pos] != ")" {
            return Err("missing ')'");
        }
        *pos += 1;
        return Ok(v);
    }

    // Binary operator check: `lhs op rhs`
    if *pos + 2 < toks.len() {
        let lhs = toks[*pos].as_str();
        let op = toks[*pos + 1].as_str();
        let rhs = toks[*pos + 2].as_str();
        match op {
            "=" | "==" => {
                *pos += 3;
                return Ok(if ext {
                    glob_match(rhs, lhs)
                } else {
                    lhs == rhs
                });
            }
            "!=" => {
                *pos += 3;
                return Ok(if ext {
                    !glob_match(rhs, lhs)
                } else {
                    lhs != rhs
                });
            }
            "<" => {
                *pos += 3;
                return Ok(lhs < rhs);
            }
            ">" => {
                *pos += 3;
                return Ok(lhs > rhs);
            }
            "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                *pos += 3;
                let a = lhs.trim().parse::<i64>().map_err(|_| "integer expression expected")?;
                let b = rhs.trim().parse::<i64>().map_err(|_| "integer expression expected")?;
                return Ok(match op {
                    "-eq" => a == b,
                    "-ne" => a != b,
                    "-lt" => a < b,
                    "-le" => a <= b,
                    "-gt" => a > b,
                    "-ge" => a >= b,
                    _ => false,
                });
            }
            "-ef" => {
                *pos += 3;
                let a = fs_utils::resolve_symlink_path(&resolve_term_path(term, lhs));
                let b = fs_utils::resolve_symlink_path(&resolve_term_path(term, rhs));
                return Ok(a == b);
            }
            _ => {}
        }
    }

    // Unary operator check: `op arg`
    if *pos + 1 < toks.len() {
        let op = toks[*pos].as_str();
        let arg = toks[*pos + 1].as_str();
        if let Some(res) = eval_unary_test(term, op, arg) {
            *pos += 2;
            return Ok(res);
        }
    }

    // Standalone string: non-empty is true
    let s = toks[*pos].as_str();
    *pos += 1;
    Ok(!s.is_empty())
}

fn eval_unary_test(term: &TerminalState, op: &str, arg: &str) -> Option<bool> {
    match op {
        "-z" => Some(arg.is_empty()),
        "-n" => Some(!arg.is_empty()),
        "-e" => Some(vfs_exists(term, arg)),
        "-d" => Some(vfs_is_dir(term, arg)),
        "-f" => Some(vfs_is_file(term, arg)),
        "-s" => Some(vfs_file_size(term, arg).unwrap_or(0) > 0),
        "-L" | "-h" => {
            let abs = resolve_term_path(term, arg);
            Some(fs_utils::resolve_symlink_path(&abs) != abs)
        }
        "-r" => {
            if !vfs_exists(term, arg) {
                return Some(false);
            }
            let abs = resolve_term_path(term, arg);
            if fs::procfs::is_virtual_path(&abs) {
                return Some(true);
            }
            let perms = auth::get_perms(abs.trim_start_matches('/'));
            Some((perms.mode & 0o444) != 0)
        }
        "-w" => {
            if !vfs_exists(term, arg) {
                return Some(false);
            }
            let abs = resolve_term_path(term, arg);
            if abs == "/dev/null" {
                return Some(true);
            }
            if fs::procfs::is_virtual_path(&abs) {
                return Some(false);
            }
            let perms = auth::get_perms(abs.trim_start_matches('/'));
            Some((perms.mode & 0o222) != 0)
        }
        "-x" => {
            if !vfs_exists(term, arg) {
                return Some(false);
            }
            if vfs_is_dir(term, arg) {
                return Some(true);
            }
            let abs = resolve_term_path(term, arg);
            let perms = auth::get_perms(abs.trim_start_matches('/'));
            Some((perms.mode & 0o111) != 0 || abs.ends_with(".elf") || abs.ends_with(".sh"))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Single-Command Dispatch: Builtins -> shell_compat::dispatch -> Legacy shell.rs
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn dispatch_command_inner(
    term: &mut TerminalState,
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
    force_builtin_only: bool,
    bypass_aliases: bool,
) -> EvalOutput {
    let _ = bypass_aliases;

    // 1. Parser / POSIX / Bash / Zsh builtins
    if let Some(res) = try_builtin(term, prog, args, stdin, summary, state) {
        return res;
    }

    if force_builtin_only {
        return EvalOutput::err(format!("builtin: {}: not a shell builtin", prog), 1);
    }

    // 2. Full Linux & macOS Compatibility Suite (`shell_compat::dispatch`)
    let compat_opt: Option<CompatResult> = {
        let mut ctx = ShellContext {
            cwd: &mut term.cwd,
            prev_cwd: &mut term.prev_cwd,
            env: &mut term.env,
            aliases: &mut term.aliases,
            history: &term.history,
            dir_stack: &mut term.dir_stack,
            last_exit_code: term.last_exit_code,
            active_ui: term.active_ui,
            active_theme: term.active_theme,
            summary,
        };
        shell_compat::dispatch(prog, args, stdin, &mut ctx)
    };
    if let Some(res) = compat_opt {
        return EvalOutput {
            lines: res.lines,
            exit_code: res.exit_code,
            action: res.action,
        };
    }

    // 3. Existing WMOS shell commands & Ring-3 ELF64 execution fallback
    let (lines, exit_code, action) = term.execute_legacy_command(prog, args, stdin, summary);
    EvalOutput {
        lines,
        exit_code,
        action,
    }
}

fn try_builtin(
    term: &mut TerminalState,
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> Option<EvalOutput> {
    match prog {
        ":" | "true" => Some(EvalOutput::empty(0)),
        "false" => Some(EvalOutput::empty(1)),
        "test" | "[" | "[[" => Some(builtin_test(term, prog, args)),
        "break" => {
            state.flow = FlowControl::Break;
            Some(EvalOutput::empty(0))
        }
        "continue" => {
            state.flow = FlowControl::Continue;
            Some(EvalOutput::empty(0))
        }
        "exit" => {
            let code = args
                .first()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(term.last_exit_code);
            state.flow = FlowControl::Exit(code);
            Some(EvalOutput::empty(code))
        }
        "return" => {
            let code = args
                .first()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(term.last_exit_code);
            state.flow = FlowControl::Return(code);
            Some(EvalOutput::empty(code))
        }
        "cd" => Some(builtin_cd(term, args)),
        "pushd" => Some(builtin_pushd(term, args)),
        "popd" => Some(builtin_popd(term)),
        "dirs" => Some(builtin_dirs(term, args)),
        "export" => Some(builtin_export(term, args)),
        "unset" => Some(builtin_unset(term, args)),
        "printenv" => Some(builtin_printenv(term, args)),
        "set" => Some(builtin_set(term, args, state)),
        "alias" => Some(builtin_alias(term, args)),
        "unalias" => Some(builtin_unalias(term, args)),
        "history" => Some(builtin_history(term, args)),
        "umask" => Some(builtin_umask(term, args)),
        "ulimit" => Some(builtin_ulimit(args)),
        "type" => Some(builtin_type(term, args)),
        "whereis" => Some(builtin_whereis(term, args)),
        "which" => Some(builtin_which(term, args)),
        "eval" => Some(builtin_eval(term, args, stdin, summary, state)),
        "command" => Some(builtin_command(term, args, stdin, summary, state)),
        "builtin" => Some(builtin_builtin(term, args, stdin, summary, state)),
        "source" | "." => Some(builtin_source(term, args, stdin, summary, state)),
        "sh" | "bash" | "zsh" => Some(builtin_subshell(term, prog, args, stdin, summary, state)),
        _ => None,
    }
}

fn builtin_cd(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    let mut arg_idx = 0usize;
    while arg_idx < args.len() && (args[arg_idx] == "-L" || args[arg_idx] == "-P" || args[arg_idx] == "--") {
        let stop = args[arg_idx] == "--";
        arg_idx += 1;
        if stop {
            break;
        }
    }
    let target_raw = args.get(arg_idx).map(|s| s.as_str()).unwrap_or("~");
    if target_raw == "-" {
        let next_cwd = term.prev_cwd.clone();
        if !vfs_is_dir(term, &next_cwd) {
            return EvalOutput::err(format!("cd: no such directory: {}", next_cwd), 1);
        }
        let old = core::mem::replace(&mut term.cwd, next_cwd.clone());
        term.prev_cwd = old.clone();
        term.env.insert(String::from("OLDPWD"), old);
        term.env.insert(String::from("PWD"), next_cwd.clone());
        return EvalOutput::ok_lines(vec![(next_cwd, color::TERM_CYAN)]);
    }

    let resolved = fs_utils::resolve_symlink_path(&resolve_term_path(term, target_raw));
    let target_fs = resolved.trim_start_matches('/');
    if resolved == "/" || fs::is_dir(target_fs) || fs::procfs::is_virtual_dir(&resolved) {
        let old = core::mem::replace(&mut term.cwd, resolved.clone());
        term.prev_cwd = old.clone();
        term.env.insert(String::from("OLDPWD"), old);
        term.env.insert(String::from("PWD"), resolved);
        EvalOutput::empty(0)
    } else {
        EvalOutput::err(format!("cd: no such directory: {}", target_raw), 1)
    }
}

fn builtin_pushd(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    if let Some(dir_arg) = args.first() {
        let resolved = fs_utils::resolve_symlink_path(&resolve_term_path(term, dir_arg));
        let fs_p = resolved.trim_start_matches('/');
        if resolved != "/" && !fs::is_dir(fs_p) && !fs::procfs::is_virtual_dir(&resolved) {
            return EvalOutput::err(format!("pushd: {}: No such file or directory", dir_arg), 1);
        }
        let old = core::mem::replace(&mut term.cwd, resolved.clone());
        term.dir_stack.push(old.clone());
        term.prev_cwd = old.clone();
        term.env.insert(String::from("OLDPWD"), old);
        term.env.insert(String::from("PWD"), resolved);
    } else {
        let Some(top) = term.dir_stack.pop() else {
            return EvalOutput::err(String::from("pushd: no other directory"), 1);
        };
        let old = core::mem::replace(&mut term.cwd, top.clone());
        term.dir_stack.push(old.clone());
        term.prev_cwd = old.clone();
        term.env.insert(String::from("OLDPWD"), old);
        term.env.insert(String::from("PWD"), top);
    }
    EvalOutput::ok_lines(vec![(format_dir_stack_line(term), color::TERM_CYAN)])
}

fn builtin_popd(term: &mut TerminalState) -> EvalOutput {
    let Some(top) = term.dir_stack.pop() else {
        return EvalOutput::err(String::from("popd: directory stack empty"), 1);
    };
    let old = core::mem::replace(&mut term.cwd, top.clone());
    term.prev_cwd = old.clone();
    term.env.insert(String::from("OLDPWD"), old);
    term.env.insert(String::from("PWD"), top);
    EvalOutput::ok_lines(vec![(format_dir_stack_line(term), color::TERM_CYAN)])
}

fn builtin_dirs(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    let mut clear = false;
    let mut verbose = false;
    let mut per_line = false;
    let mut full = false;
    for a in args {
        if a.starts_with('-') {
            for ch in a.chars().skip(1) {
                match ch {
                    'c' => clear = true,
                    'v' => verbose = true,
                    'p' => per_line = true,
                    'l' => full = true,
                    _ => {}
                }
            }
        }
    }
    if clear {
        term.dir_stack.clear();
        return EvalOutput::empty(0);
    }
    let home = String::from(home_dir(term));
    let fmt_entry = |p: &str| -> String {
        if full {
            String::from(p)
        } else if p == home {
            String::from("~")
        } else if let Some(rest) = p.strip_prefix(&format!("{}/", home)) {
            format!("~/{}", rest)
        } else {
            String::from(p)
        }
    };
    let mut entries = Vec::with_capacity(1 + term.dir_stack.len());
    entries.push(fmt_entry(&term.cwd));
    for d in term.dir_stack.iter().rev() {
        entries.push(fmt_entry(d));
    }
    let mut out = Vec::new();
    if verbose {
        for (i, e) in entries.into_iter().enumerate() {
            out.push((format!("{:2}  {}", i, e), color::TERM_CYAN));
        }
    } else if per_line {
        for e in entries {
            out.push((e, color::TERM_CYAN));
        }
    } else {
        out.push((entries.join(" "), color::TERM_CYAN));
    }
    EvalOutput::ok_lines(out)
}

fn format_dir_stack_line(term: &TerminalState) -> String {
    let mut entries = Vec::with_capacity(1 + term.dir_stack.len());
    entries.push(term.cwd.as_str());
    for d in term.dir_stack.iter().rev() {
        entries.push(d.as_str());
    }
    entries.join(" ")
}

fn builtin_export(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    if args.is_empty() || (args.len() == 1 && args[0] == "-p") {
        let mut out = Vec::new();
        for (k, v) in &term.env {
            out.push((format!("declare -x {}=\"{}\"", k, v), color::TEXT_PRIMARY));
        }
        return EvalOutput::ok_lines(out);
    }
    let mut unexport = false;
    for a in args {
        if a == "-n" {
            unexport = true;
            continue;
        }
        if a == "-p" {
            continue;
        }
        if unexport {
            term.env.remove(a.as_str());
        } else if let Some((k, v)) = a.split_once('=') {
            let key = k.trim();
            if is_valid_ident(key) {
                term.env.insert(String::from(key), String::from(v));
            } else {
                return EvalOutput::err(format!("export: `{}`: not a valid identifier", a), 1);
            }
        } else if is_valid_ident(a) {
            term.env.entry(a.clone()).or_insert_with(String::new);
        } else {
            return EvalOutput::err(format!("export: `{}`: not a valid identifier", a), 1);
        }
    }
    EvalOutput::empty(0)
}

fn builtin_unset(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    for a in args {
        if a == "-v" || a == "-f" {
            continue;
        }
        term.env.remove(a.as_str());
    }
    EvalOutput::empty(0)
}

fn builtin_printenv(term: &TerminalState, args: &[String]) -> EvalOutput {
    if args.is_empty() {
        let mut out = Vec::new();
        for (k, v) in &term.env {
            out.push((format!("{}={}", k, v), color::TEXT_PRIMARY));
        }
        return EvalOutput::ok_lines(out);
    }
    let mut out = Vec::new();
    let mut all_found = true;
    for k in args {
        if let Some(v) = term.env.get(k.as_str()) {
            out.push((v.clone(), color::TEXT_PRIMARY));
        } else {
            all_found = false;
        }
    }
    EvalOutput {
        lines: out,
        exit_code: if all_found { 0 } else { 1 },
        action: ShellAction::None,
    }
}

fn builtin_set(term: &TerminalState, args: &[String], state: &mut ExecState) -> EvalOutput {
    if args.is_empty() {
        let mut out = Vec::new();
        for (k, v) in &term.env {
            out.push((format!("{}={}", k, v), color::TEXT_PRIMARY));
        }
        return EvalOutput::ok_lines(out);
    }
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            state.positional = args[i + 1..].to_vec();
            break;
        }
        if a == "-o" || a == "+o" {
            let enable = a == "-o";
            if let Some(opt) = args.get(i + 1).map(|s| s.as_str()) {
                match opt {
                    "pipefail" => state.pipefail = enable,
                    "errexit" => state.errexit = enable,
                    "nounset" => state.nounset = enable,
                    _ => {}
                }
                i += 2;
                continue;
            } else {
                let out = vec![
                    (
                        format!(
                            "errexit        \t{}",
                            if state.errexit { "on" } else { "off" }
                        ),
                        color::TEXT_PRIMARY,
                    ),
                    (
                        format!(
                            "nounset        \t{}",
                            if state.nounset { "on" } else { "off" }
                        ),
                        color::TEXT_PRIMARY,
                    ),
                    (
                        format!(
                            "pipefail       \t{}",
                            if state.pipefail { "on" } else { "off" }
                        ),
                        color::TEXT_PRIMARY,
                    ),
                ];
                return EvalOutput::ok_lines(out);
            }
        }
        if a.starts_with('-') || a.starts_with('+') {
            let enable = a.starts_with('-');
            for ch in a.chars().skip(1) {
                match ch {
                    'e' => state.errexit = enable,
                    'u' => state.nounset = enable,
                    _ => {}
                }
            }
            i += 1;
            continue;
        }
        state.positional = args[i..].to_vec();
        break;
    }
    EvalOutput::empty(0)
}

fn builtin_alias(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    if args.is_empty() {
        let mut out = Vec::new();
        for (k, v) in &term.aliases {
            out.push((format!("alias {}='{}'", k, v), color::TERM_CYAN));
        }
        return EvalOutput::ok_lines(out);
    }
    let mut out = Vec::new();
    let mut ok = true;
    for a in args {
        if a == "-p" {
            for (k, v) in &term.aliases {
                out.push((format!("alias {}='{}'", k, v), color::TERM_CYAN));
            }
            continue;
        }
        if let Some((k, v)) = a.split_once('=') {
            term.aliases.insert(String::from(k.trim()), String::from(v));
        } else if let Some(v) = term.aliases.get(a.as_str()) {
            out.push((format!("alias {}='{}'", a, v), color::TERM_CYAN));
        } else {
            out.push((format!("alias: {}: not found", a), color::DOT_RED));
            ok = false;
        }
    }
    EvalOutput {
        lines: out,
        exit_code: if ok { 0 } else { 1 },
        action: ShellAction::None,
    }
}

fn builtin_unalias(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    if args.is_empty() {
        return EvalOutput::err(String::from("usage: unalias [-a] name..."), 1);
    }
    if args.iter().any(|a| a == "-a") {
        term.aliases.clear();
        return EvalOutput::empty(0);
    }
    let mut out = Vec::new();
    let mut ok = true;
    for a in args {
        if term.aliases.remove(a.as_str()).is_none() {
            out.push((format!("unalias: {}: not found", a), color::DOT_RED));
            ok = false;
        }
    }
    EvalOutput {
        lines: out,
        exit_code: if ok { 0 } else { 1 },
        action: ShellAction::None,
    }
}

fn builtin_history(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    if args.iter().any(|a| a == "-c") {
        term.history.clear();
        return EvalOutput::empty(0);
    }
    let limit = args
        .first()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(term.history.len());
    let start = term.history.len().saturating_sub(limit);
    let mut out = Vec::new();
    for (idx, h) in term.history.iter().enumerate().skip(start) {
        out.push((format!("{:4}  {}", idx + 1, h), color::TEXT_PRIMARY));
    }
    EvalOutput::ok_lines(out)
}

fn builtin_umask(term: &mut TerminalState, args: &[String]) -> EvalOutput {
    if args.is_empty() {
        return EvalOutput::ok_lines(vec![(format!("{:04o}", term.umask_val), color::TERM_CYAN)]);
    }
    if args[0] == "-S" {
        let perm = (!term.umask_val) & 0o777;
        let fmt_tri = |bits: u16| -> String {
            let mut s = String::new();
            if (bits & 4) != 0 {
                s.push('r');
            }
            if (bits & 2) != 0 {
                s.push('w');
            }
            if (bits & 1) != 0 {
                s.push('x');
            }
            s
        };
        let sym = format!(
            "u={},g={},o={}",
            fmt_tri((perm >> 6) & 7),
            fmt_tri((perm >> 3) & 7),
            fmt_tri(perm & 7)
        );
        return EvalOutput::ok_lines(vec![(sym, color::TERM_CYAN)]);
    }
    match u16::from_str_radix(args[0].trim(), 8) {
        Ok(m) if m <= 0o777 => {
            term.umask_val = m;
            EvalOutput::empty(0)
        }
        _ => EvalOutput::err(format!("umask: {}: octal number out of range", args[0]), 1),
    }
}

fn builtin_ulimit(args: &[String]) -> EvalOutput {
    let flag = args.first().map(|s| s.as_str()).unwrap_or("-f");
    let lines = match flag {
        "-a" => vec![
            (String::from("core file size          (blocks, -c) 0"), color::TEXT_PRIMARY),
            (String::from("data seg size           (kbytes, -d) unlimited"), color::TEXT_PRIMARY),
            (String::from("file size               (blocks, -f) unlimited"), color::TEXT_PRIMARY),
            (String::from("max locked memory       (kbytes, -l) 65536"), color::TEXT_PRIMARY),
            (String::from("max memory size         (kbytes, -m) unlimited"), color::TEXT_PRIMARY),
            (String::from("open files                      (-n) 1024"), color::TEXT_PRIMARY),
            (String::from("pipe size            (512 bytes, -p) 8"), color::TEXT_PRIMARY),
            (String::from("stack size              (kbytes, -s) 8192"), color::TEXT_PRIMARY),
            (String::from("cpu time               (seconds, -t) unlimited"), color::TEXT_PRIMARY),
            (String::from("max user processes              (-u) 256"), color::TEXT_PRIMARY),
            (String::from("virtual memory          (kbytes, -v) unlimited"), color::TEXT_PRIMARY),
        ],
        "-n" => vec![(String::from("1024"), color::TERM_CYAN)],
        "-s" => vec![(String::from("8192"), color::TERM_CYAN)],
        "-u" => vec![(String::from("256"), color::TERM_CYAN)],
        "-c" => vec![(String::from("0"), color::TERM_CYAN)],
        "-p" => vec![(String::from("8"), color::TERM_CYAN)],
        "-f" | "-v" | "-m" | "-d" | "-t" => vec![(String::from("unlimited"), color::TERM_CYAN)],
        _ => vec![(String::from("unlimited"), color::TERM_CYAN)],
    };
    EvalOutput::ok_lines(lines)
}

fn find_elf_bin(name: &str) -> Option<String> {
    let disk_p = format!("disk/bin/{}.elf", name);
    if fs::file_size(&disk_p).is_some() {
        return Some(format!("/{}", disk_p));
    }
    let ram_p = format!("bin/{}.elf", name);
    if fs::file_size(&ram_p).is_some() {
        return Some(format!("/{}", ram_p));
    }
    None
}

fn is_parser_builtin(name: &str) -> bool {
    PARSER_BUILTINS.contains(&name)
}

fn is_known_bin_cmd(name: &str) -> bool {
    shell_compat::is_compat_command(name)
        || crate::shell::COMMANDS.contains(&name)
        || crate::shell::EXTRA_BUILTINS.contains(&name)
}

fn builtin_type(term: &TerminalState, args: &[String]) -> EvalOutput {
    let mut show_all = false;
    let mut type_only = false;
    let mut targets = Vec::new();
    for a in args {
        if a == "-a" {
            show_all = true;
        } else if a == "-t" {
            type_only = true;
        } else if !a.starts_with('-') {
            targets.push(a.as_str());
        }
    }
    if targets.is_empty() {
        return EvalOutput::err(String::from("usage: type [-a] [-t] <name...>"), 1);
    }
    let mut out = Vec::new();
    let mut all_found = true;
    for t in targets {
        let mut found = false;
        if let Some(a) = term.aliases.get(t) {
            found = true;
            let msg = if type_only {
                String::from("alias")
            } else {
                format!("{} is aliased to `{}'", t, a)
            };
            out.push((msg, color::TERM_CYAN));
            if !show_all {
                continue;
            }
        }
        if is_parser_builtin(t) {
            found = true;
            let msg = if type_only {
                String::from("builtin")
            } else {
                format!("{} is a shell builtin", t)
            };
            out.push((msg, color::TERM_GREEN));
            if !show_all {
                continue;
            }
        }
        if let Some(elf_p) = find_elf_bin(t) {
            found = true;
            let msg = if type_only {
                String::from("file")
            } else {
                format!("{} is {}", t, elf_p)
            };
            out.push((msg, color::TERM_GREEN));
            if !show_all {
                continue;
            }
        }
        if is_known_bin_cmd(t) {
            found = true;
            let msg = if type_only {
                String::from("file")
            } else {
                format!("{} is /bin/{}", t, t)
            };
            out.push((msg, color::TERM_GREEN));
        }
        if !found {
            all_found = false;
            if !type_only {
                out.push((format!("type: {}: not found", t), color::DOT_RED));
            }
        }
    }
    EvalOutput {
        lines: out,
        exit_code: if all_found { 0 } else { 1 },
        action: ShellAction::None,
    }
}

fn builtin_whereis(term: &TerminalState, args: &[String]) -> EvalOutput {
    let _ = term;
    if args.is_empty() {
        return EvalOutput::err(String::from("usage: whereis <name...>"), 1);
    }
    let mut out = Vec::new();
    for t in args {
        if t.starts_with('-') {
            continue;
        }
        let mut paths = Vec::new();
        if let Some(elf_p) = find_elf_bin(t) {
            paths.push(elf_p);
        }
        if is_known_bin_cmd(t) || is_parser_builtin(t) {
            paths.push(format!("/bin/{}", t));
            paths.push(format!("/usr/share/man/man1/{}.1", t));
        }
        let line = if paths.is_empty() {
            format!("{}:", t)
        } else {
            format!("{}: {}", t, paths.join(" "))
        };
        out.push((line, color::TERM_CYAN));
    }
    EvalOutput::ok_lines(out)
}

fn builtin_which(term: &TerminalState, args: &[String]) -> EvalOutput {
    let mut show_all = false;
    let mut targets = Vec::new();
    for a in args {
        if a == "-a" {
            show_all = true;
        } else if !a.starts_with('-') {
            targets.push(a.as_str());
        }
    }
    if targets.is_empty() {
        return EvalOutput::err(String::from("usage: which [-a] <cmd...>"), 1);
    }
    let mut out = Vec::new();
    let mut all_found = true;
    for t in targets {
        let mut found = false;
        if let Some(a) = term.aliases.get(t) {
            found = true;
            out.push((format!("{}: aliased to {}", t, a), color::TERM_CYAN));
            if !show_all {
                continue;
            }
        }
        if is_parser_builtin(t) {
            found = true;
            out.push((format!("{}: shell built-in command", t), color::TERM_GREEN));
            if !show_all {
                continue;
            }
        }
        if let Some(elf_p) = find_elf_bin(t) {
            found = true;
            out.push((elf_p, color::TERM_GREEN));
            if !show_all {
                continue;
            }
        }
        if is_known_bin_cmd(t) {
            found = true;
            out.push((format!("/bin/{}", t), color::TERM_GREEN));
        }
        if !found {
            all_found = false;
            out.push((format!("{} not found", t), color::DOT_RED));
        }
    }
    EvalOutput {
        lines: out,
        exit_code: if all_found { 0 } else { 1 },
        action: ShellAction::None,
    }
}

fn builtin_eval(
    term: &mut TerminalState,
    args: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    if args.is_empty() {
        return EvalOutput::empty(0);
    }
    let joined = args.join(" ");
    eval_source(term, &joined, stdin, summary, state)
}

fn builtin_command(
    term: &mut TerminalState,
    args: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    if args.is_empty() {
        return EvalOutput::empty(0);
    }
    if args[0] == "-v" || args[0] == "-V" {
        let verbose = args[0] == "-V";
        let mut out = Vec::new();
        let mut ok = true;
        for t in &args[1..] {
            if is_parser_builtin(t) {
                let msg = if verbose {
                    format!("{} is a shell builtin", t)
                } else {
                    t.clone()
                };
                out.push((msg, color::TERM_GREEN));
            } else if let Some(elf_p) = find_elf_bin(t) {
                let msg = if verbose {
                    format!("{} is {}", t, elf_p)
                } else {
                    elf_p
                };
                out.push((msg, color::TERM_GREEN));
            } else if is_known_bin_cmd(t) {
                let msg = if verbose {
                    format!("{} is /bin/{}", t, t)
                } else {
                    format!("/bin/{}", t)
                };
                out.push((msg, color::TERM_GREEN));
            } else {
                ok = false;
            }
        }
        return EvalOutput {
            lines: out,
            exit_code: if ok { 0 } else { 1 },
            action: ShellAction::None,
        };
    }
    let idx = if args[0] == "-p" || args[0] == "--" {
        1
    } else {
        0
    };
    if idx >= args.len() {
        return EvalOutput::empty(0);
    }
    dispatch_command_inner(
        term,
        &args[idx],
        &args[idx + 1..],
        stdin,
        summary,
        state,
        false,
        true,
    )
}

fn builtin_builtin(
    term: &mut TerminalState,
    args: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    let Some(first) = args.first() else {
        return EvalOutput::empty(0);
    };
    dispatch_command_inner(term, first, &args[1..], stdin, summary, state, true, true)
}

fn builtin_source(
    term: &mut TerminalState,
    args: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    let Some(path) = args.first() else {
        return EvalOutput::err(String::from("source: filename argument required"), 2);
    };
    let Some(script) = read_vfs_text(term, path) else {
        return EvalOutput::err(format!("source: {}: No such file or directory", path), 1);
    };

    let saved_pos = state.positional.clone();
    let saved_script = state.script_mode;
    if args.len() > 1 {
        state.positional = args[1..].to_vec();
    }
    state.script_mode = true;

    let mut res = eval_source(term, &script, stdin, summary, state);
    if let FlowControl::Return(code) = state.flow {
        state.flow = FlowControl::None;
        res.exit_code = code;
    }

    state.positional = saved_pos;
    state.script_mode = saved_script;
    res
}

fn builtin_subshell(
    term: &mut TerminalState,
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    summary: &BootSummary,
    state: &mut ExecState,
) -> EvalOutput {
    if state.eval_depth >= MAX_EVAL_DEPTH {
        return EvalOutput::err(format!("{}: maximum recursion depth exceeded", prog), 1);
    }

    let mut idx = 0usize;
    let mut errexit = false;
    let mut nounset = false;
    let mut syntax_only = false;
    let mut inline_cmd: Option<String> = None;

    while idx < args.len() {
        let a = args[idx].as_str();
        if a == "--version" || a == "-V" {
            let banner = match prog {
                "bash" => "GNU bash, version 5.2.37(1)-release (x86_64-wmos-posix)",
                "zsh" => "zsh 5.9 (x86_64-apple-wmos)",
                _ => "wsh (WMOS POSIX sh) v87.0.0",
            };
            return EvalOutput::ok_lines(vec![(String::from(banner), color::TERM_CYAN)]);
        }
        if a == "-c" {
            if idx + 1 >= args.len() {
                return EvalOutput::err(format!("{}: -c: option requires an argument", prog), 2);
            }
            inline_cmd = Some(args[idx + 1].clone());
            idx += 2;
            break;
        }
        if a == "--" {
            idx += 1;
            break;
        }
        if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'e' => errexit = true,
                    'u' => nounset = true,
                    'n' => syntax_only = true,
                    _ => {}
                }
            }
            idx += 1;
            continue;
        }
        break;
    }

    let (script, sub_arg0, sub_pos) = if let Some(cmd_str) = inline_cmd {
        let a0 = args
            .get(idx)
            .cloned()
            .unwrap_or_else(|| String::from(prog));
        let pos = if idx + 1 < args.len() {
            args[idx + 1..].to_vec()
        } else {
            Vec::new()
        };
        (cmd_str, a0, pos)
    } else if idx < args.len() {
        let path = &args[idx];
        let Some(text) = read_vfs_text(term, path) else {
            return EvalOutput::err(format!("{}: {}: No such file or directory", prog, path), 127);
        };
        let pos = args[idx + 1..].to_vec();
        (text, path.clone(), pos)
    } else if let Some(s) = stdin {
        (String::from(s), String::from(prog), Vec::new())
    } else {
        return EvalOutput::ok_lines(vec![(
            format!("{} (WMOS v87.0.0 POSIX shell): pass -c '<script>' or <file.sh>", prog),
            color::TERM_CYAN,
        )]);
    };

    if syntax_only {
        let toks = tokenize_shell(&script, true);
        let mut p = Parser::new(toks);
        return match p.parse_program() {
            Ok(_) => EvalOutput::empty(0),
            Err(e) => EvalOutput::err(format!("{}: syntax error: {}", prog, e), 2),
        };
    }

    // Isolate shell environment & cwd for the child subshell
    let saved_cwd = term.cwd.clone();
    let saved_prev_cwd = term.prev_cwd.clone();
    let saved_env: BTreeMap<String, String> = term.env.clone();
    let saved_aliases: BTreeMap<String, String> = term.aliases.clone();
    let saved_dir_stack = term.dir_stack.clone();
    let saved_umask = term.umask_val;

    let mut sub_state = ExecState {
        positional: sub_pos,
        arg0: sub_arg0,
        eval_depth: state.eval_depth + 1,
        subst_depth: state.subst_depth,
        errexit,
        nounset,
        pipefail: false,
        flow: FlowControl::None,
        script_mode: true,
        alias_stack: Vec::new(),
        last_subst_code: None,
    };

    let mut res = eval_source(term, &script, stdin, summary, &mut sub_state);
    if let FlowControl::Exit(code) | FlowControl::Return(code) = sub_state.flow {
        res.exit_code = code;
    }

    // Restore parent shell state (VFS file writes persist across subshells!)
    term.cwd = saved_cwd;
    term.prev_cwd = saved_prev_cwd;
    term.env = saved_env;
    term.aliases = saved_aliases;
    term.dir_stack = saved_dir_stack;
    term.umask_val = saved_umask;
    res
}

// ---------------------------------------------------------------------------
// VFS & Helper Utilities
// ---------------------------------------------------------------------------

fn home_dir(term: &TerminalState) -> &str {
    term.env
        .get("HOME")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("/home/wmos")
}

fn resolve_term_path(term: &TerminalState, raw: &str) -> String {
    let trimmed = raw.trim();
    let home = home_dir(term);
    let combined = if trimmed.is_empty() || trimmed == "~" {
        String::from(home)
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("{}/{}", home.trim_end_matches('/'), rest)
    } else if trimmed.starts_with('/') {
        String::from(trimmed)
    } else if term.cwd == "/" {
        format!("/{}", trimmed)
    } else {
        format!("{}/{}", term.cwd.trim_end_matches('/'), trimmed)
    };

    let mut parts: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        String::from("/")
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn read_vfs_text(term: &TerminalState, raw: &str) -> Option<String> {
    let abs = resolve_term_path(term, raw);
    let resolved = fs_utils::resolve_symlink_path(&abs);
    if fs::procfs::is_virtual_path(&resolved) {
        if let Some(bytes) = fs::procfs::read_virtual(&resolved) {
            return Some(String::from(String::from_utf8_lossy(&bytes)));
        }
    }
    let bytes = fs::read(resolved.trim_start_matches('/'))?;
    Some(String::from(String::from_utf8_lossy(&bytes)))
}

fn write_vfs_output(
    term: &TerminalState,
    raw: &str,
    data: &[u8],
    append: bool,
) -> Result<usize, &'static str> {
    let abs = resolve_term_path(term, raw);
    let resolved = fs_utils::resolve_symlink_path(&abs);
    if resolved == "/dev/null" {
        return Ok(data.len());
    }
    let fs_p = resolved.trim_start_matches('/');
    if append {
        fs::append(fs_p, data)
    } else {
        fs::write(fs_p, data)
    }
}

fn vfs_is_dir(term: &TerminalState, raw: &str) -> bool {
    let abs = resolve_term_path(term, raw);
    let resolved = fs_utils::resolve_symlink_path(&abs);
    resolved == "/"
        || fs::is_dir(resolved.trim_start_matches('/'))
        || fs::procfs::is_virtual_dir(&resolved)
}

fn vfs_file_size(term: &TerminalState, raw: &str) -> Option<usize> {
    let abs = resolve_term_path(term, raw);
    let resolved = fs_utils::resolve_symlink_path(&abs);
    if fs::procfs::is_virtual_path(&resolved) {
        if fs::procfs::is_virtual_dir(&resolved) {
            return None;
        }
        return fs::procfs::read_virtual(&resolved).map(|b| b.len());
    }
    fs::file_size(resolved.trim_start_matches('/'))
}

fn vfs_is_file(term: &TerminalState, raw: &str) -> bool {
    !vfs_is_dir(term, raw) && vfs_file_size(term, raw).is_some()
}

fn vfs_exists(term: &TerminalState, raw: &str) -> bool {
    vfs_is_dir(term, raw) || vfs_file_size(term, raw).is_some()
}

fn is_valid_ident(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || !(b[0].is_ascii_alphabetic() || b[0] == b'_') {
        return false;
    }
    b[1..]
        .iter()
        .all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}

fn is_assignment_word(raw: &str) -> bool {
    let Some((lhs, _)) = raw.split_once('=') else {
        return false;
    };
    is_valid_ident(lhs)
}

fn has_quotes_or_escape(raw: &str) -> bool {
    raw.bytes()
        .any(|b| matches!(b, b'\'' | b'"' | b'\\' | b'$' | b'`'))
}

// ---------------------------------------------------------------------------
// Self-Test (`parser_v72_selftest`)
// ---------------------------------------------------------------------------

pub fn parser_v72_selftest() -> bool {
    let dummy_summary = BootSummary {
        limine_revision: 0,
        hhdm_offset: 0,
        memmap_entries: 0,
        total_ram_bytes: 0,
        usable_ram_bytes: 0,
        fb: crate::boot_info::FramebufferInfo {
            addr: core::ptr::null_mut(),
            width: 1280,
            height: 800,
            pitch: 1280 * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        },
    };

    let run = |term: &mut TerminalState, cmd: &str| -> (Vec<String>, i32) {
        let mut st = ExecState::interactive();
        let res = eval_source(term, cmd, None, &dummy_summary, &mut st);
        term.set_exit_code(res.exit_code);
        let texts = res.lines.into_iter().map(|(s, _)| s).collect();
        (texts, res.exit_code)
    };

    let mut term = TerminalState::new(&dummy_summary, true);

    // 1. chains: `;`, `&&`, `||`, `!` negation
    let (c1, e1) = run(&mut term, "false || echo ok");
    let (c2, e2) = run(&mut term, "true && echo yes");
    let (c3, e3) = run(&mut term, "false && echo no");
    let (c4, e4) = run(&mut term, "echo s1; echo s2");
    let (_, e5) = run(&mut term, "! false");
    let (_, e6) = run(&mut term, "! true");
    let chains_ok = e1 == 0
        && c1 == vec![String::from("ok")]
        && e2 == 0
        && c2 == vec![String::from("yes")]
        && e3 != 0
        && c3.is_empty()
        && e4 == 0
        && c4 == vec![String::from("s1"), String::from("s2")]
        && e5 == 0
        && e6 == 1;

    // 2. redir: `>`, `>>`, `<`, `<<<`, `2>/dev/null`, multi-stage pipes
    let _ = fs::remove("tmp/.v72_r.txt");
    let (_, re1) = run(&mut term, "echo line1 > /tmp/.v72_r.txt");
    let (_, re2) = run(&mut term, "echo line2 >> /tmp/.v72_r.txt");
    let (rc3, re3) = run(&mut term, "cat < /tmp/.v72_r.txt | grep line2 | wc -l");
    let (rc4, re4) = run(&mut term, "cat <<< hello-herestr");
    let (rc5, re5) = run(&mut term, "cat /tmp/.v72_missing_file_xyz 2>/dev/null");
    let _ = fs::remove("tmp/.v72_r.txt");
    let redir_ok = re1 == 0
        && re2 == 0
        && re3 == 0
        && rc3.first().map(|s| s.trim()) == Some("1")
        && re4 == 0
        && rc4 == vec![String::from("hello-herestr")]
        && re5 != 0
        && rc5.is_empty();

    // 3. expand: quotes, vars, `${...}`, `$((...))`, `$(...)`, backticks, `~`, `{...}`, glob `*`
    let (_, _) = run(&mut term, "false; X=world STR=hello");
    let (ex0, e0) = run(&mut term, "false; Z=ok && echo $Z");
    let (ex1, _) = run(&mut term, "echo 'literal $X'");
    let (ex2, _) = run(&mut term, "echo \"interp $X\"");
    let (ex3, _) = run(&mut term, "echo ${MISSING:-fallback} ${X:+alt} ${#STR}");
    let (ex4, _) = run(&mut term, "echo $((2 + 3 * 4)) $(((2 + 3) * 4)) $((0x10 + 4))");
    let (ex5, _) = run(&mut term, "echo $(echo hello) `echo bt`");
    let (ex6, _) = run(&mut term, "echo ~");
    let (ex7, _) = run(&mut term, "echo {a,b} {1..3}");
    let _ = fs::write("tmp/.v72_g1.dat", b"1");
    let _ = fs::write("tmp/.v72_g2.dat", b"2");
    let (ex8, _) = run(&mut term, "echo /tmp/.v72_g*.dat");
    let _ = fs::remove("tmp/.v72_g1.dat");
    let _ = fs::remove("tmp/.v72_g2.dat");
    let expand_ok = e0 == 0
        && ex0 == vec![String::from("ok")]
        && ex1 == vec![String::from("literal $X")]
        && ex2 == vec![String::from("interp world")]
        && ex3 == vec![String::from("fallback alt 5")]
        && ex4 == vec![String::from("14 20 20")]
        && ex5 == vec![String::from("hello bt")]
        && ex6 == vec![String::from("/home/wmos")]
        && ex7 == vec![String::from("a b 1 2 3")]
        && ex8 == vec![String::from("/tmp/.v72_g1.dat /tmp/.v72_g2.dat")];

    // 4. control: `test`/`[`/`[[`, `if/elif/else/fi`, `for`, `while`, `case`, `pushd`/`popd`/`cd -`
    let (_, ct1) = run(
        &mut term,
        "test -d /tmp && [ 5 -gt 3 ] && [[ hello == h*o && \"abc\" < \"def\" ]]",
    );
    let (ct2, _) = run(
        &mut term,
        "if false; then echo no; elif [ 2 -eq 2 ]; then echo mid; else echo end; fi",
    );
    let (ct3, _) = run(&mut term, "for x in 1 2 3; do echo $x; done");
    let (ct4, _) = run(&mut term, "i=0; while [ $i -lt 3 ]; do i=$((i + 1)); echo $i; done");
    let (ct5, _) = run(&mut term, "case foobar in baz) echo no ;; foo*) echo hit ;; esac");
    let (_, pd1) = run(&mut term, "cd / && pushd /tmp");
    let (pd2, _) = run(&mut term, "pwd");
    let (_, pd3) = run(&mut term, "popd");
    let (pd4, _) = run(&mut term, "pwd");
    let (_, cd1) = run(&mut term, "cd /tmp && cd /");
    let (cd2, cd3) = run(&mut term, "cd -");
    let control_ok = ct1 == 0
        && ct2 == vec![String::from("mid")]
        && ct3 == vec![String::from("1"), String::from("2"), String::from("3")]
        && ct4 == vec![String::from("1"), String::from("2"), String::from("3")]
        && ct5 == vec![String::from("hit")]
        && pd1 == 0
        && pd2 == vec![String::from("/tmp")]
        && pd3 == 0
        && pd4 == vec![String::from("/")]
        && cd1 == 0
        && cd3 == 0
        && cd2 == vec![String::from("/tmp")];

    // 5. script: write temp `.sh` to `tmp/.v72_test.sh`, run `sh /tmp/.v72_test.sh`, verify & clean up
    let script_body = "#!/bin/sh\n\
# v72 parser selftest script\n\
SUM=0\n\
for n in 1 2 3 4; do\n\
  SUM=$((SUM + n))\n\
done\n\
if [ $SUM -eq 10 ]; then\n\
  echo \"sum=$SUM arg=$1\"\n\
fi\n";
    let wrote_ok = fs::write("tmp/.v72_test.sh", script_body.as_bytes()).is_ok();
    let (sc_out, sc_code) = run(&mut term, "sh /tmp/.v72_test.sh wmos");
    let _ = fs::remove("tmp/.v72_test.sh");
    let script_ok = wrote_ok && sc_code == 0 && sc_out == vec![String::from("sum=10 arg=wmos")];

    let all_ok = chains_ok && redir_ok && expand_ok && control_ok && script_ok;
    if all_ok {
        crate::serial_println!(
            "[wmos] parser_v72 selftest ok chains=ok redir=ok expand=ok control=ok script=ok"
        );
    } else {
        crate::serial_println!(
            "[wmos] parser_v72 selftest FAIL chains={} redir={} expand={} control={} script={}",
            chains_ok,
            redir_ok,
            expand_ok,
            control_ok,
            script_ok
        );
    }
    all_ok
}
