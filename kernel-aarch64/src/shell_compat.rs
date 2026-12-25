//! Native ARM64 Full macOS & Linux POSIX Command-Line Compatibility Engine (`shell_compat`).
//!
//! Pure `#![no_std]` (`alloc`), 100% Rust Stable, zero floating-point instructions.
//! Implements a recursive-descent POSIX shell parser (`'...'`, `"..."`, `\`, `#`, `~`, `$VAR`,
//! `${VAR}`, `${VAR:-def}`, `${#VAR}`, `$?`, pure-integer `$((expr))`, `;`, `&&`, `||`, `|`,
//! `>`, `>>`, `<`, `<<<`, `if`/`elif`/`else`/`fi`, `for`/`in`/`do`/`done`, `test`/`[`/`[[`)
//! and 60+ Linux + macOS commands backed by live ARM64 registers, VFS, GICv2, MMU, and VirtIO.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use crate::alloc_heap;
use crate::exc;
use crate::gic;
use crate::mmu_live;
use crate::sha256;
use crate::vfs;
use crate::virtio_blk;
use crate::virtio_net;

const MAX_PARSE_DEPTH: usize = 16;
const MAX_ALIAS_DEPTH: usize = 4;
const MAX_FIND_DEPTH: usize = 24;
const MAX_HISTORY: usize = 128;

// ---------------------------------------------------------------------------
// 1. Shell State & Public Entry Points
// ---------------------------------------------------------------------------

/// Live interactive shell state for ARM64 `wsh`.
pub struct ArmShellState {
    pub cwd: String,
    pub prev_cwd: String,
    pub env: BTreeMap<String, String>,
    pub aliases: BTreeMap<String, String>,
    pub dir_stack: Vec<String>,
    pub history: Vec<String>,
    pub last_exit: i32,
}

impl ArmShellState {
    /// Initializes shell state with standard POSIX/WMOS environment and aliases.
    pub fn new() -> Self {
        let mut env = BTreeMap::new();
        env.insert(String::from("USER"), String::from("wmos"));
        env.insert(String::from("HOME"), String::from("/home/wmos"));
        env.insert(String::from("SHELL"), String::from("/bin/wsh"));
        env.insert(String::from("PWD"), String::from("/"));
        env.insert(String::from("PATH"), String::from("/bin:/usr/bin"));
        env.insert(String::from("TERM"), String::from("xterm-256color"));

        let mut aliases = BTreeMap::new();
        aliases.insert(String::from("ll"), String::from("ls -la"));
        aliases.insert(String::from("la"), String::from("ls -a"));

        Self {
            cwd: String::from("/"),
            prev_cwd: String::from("/"),
            env,
            aliases,
            dir_stack: Vec::new(),
            history: Vec::new(),
            last_exit: 0,
        }
    }

    pub fn home_dir(&self) -> &str {
        self.env
            .get("HOME")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("/home/wmos")
    }

    pub fn resolve(&self, raw: &str) -> String {
        vfs::resolve_path(&self.cwd, self.home_dir(), raw)
    }

    fn record_history(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.history.len() >= MAX_HISTORY {
            self.history.remove(0);
        }
        self.history.push(String::from(trimmed));
    }
}

/// Output captured from running a shell command line.
pub struct ExecResult {
    pub stdout: String,
    pub exit_code: i32,
}

/// Executes a full POSIX shell line (pipelines, chains, redirections, scripting, and commands).
///
/// `hw_fallback` handles ARM64 bare-metal hardware commands (`cpuinfo`, `irq`, `blk`, `net`,
/// `mmu`, `mmulive`, `el0`, `el0live`, `dtb`, `soc`, `coretest`, `virtio`, `ui`, `gui`, `edit`,
/// `sha256`, `poweroff`, etc.), returning `Some((output, exit_code))` if handled.
pub fn exec_line<F>(state: &mut ArmShellState, line: &str, mut hw_fallback: F) -> ExecResult
where
    F: FnMut(&str, &[String]) -> Option<(String, i32)>,
{
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return ExecResult {
            stdout: String::new(),
            exit_code: 0,
        };
    }

    state.record_history(trimmed);

    let tokens = match lex(trimmed) {
        Ok(t) => t,
        Err(msg) => {
            state.last_exit = 2;
            return ExecResult {
                stdout: format!("wsh: syntax error: {}\n", msg),
                exit_code: 2,
            };
        }
    };
    if tokens.is_empty() {
        return ExecResult {
            stdout: String::new(),
            exit_code: 0,
        };
    }

    let mut parser = Parser::new(&tokens);
    let node = match parser.parse_list(&[], 0) {
        Ok(Some(n)) => n,
        Ok(None) => {
            return ExecResult {
                stdout: String::new(),
                exit_code: 0,
            };
        }
        Err(msg) => {
            state.last_exit = 2;
            return ExecResult {
                stdout: format!("wsh: syntax error: {}\n", msg),
                exit_code: 2,
            };
        }
    };
    if !parser.is_eof() {
        state.last_exit = 2;
        return ExecResult {
            stdout: String::from("wsh: syntax error: unexpected token\n"),
            exit_code: 2,
        };
    }

    let (stdout, code) = eval_node(state, &node, None, false, &mut hw_fallback, 0);
    state.last_exit = code;
    ExecResult {
        stdout,
        exit_code: code,
    }
}

// ---------------------------------------------------------------------------
// 2. POSIX Lexer, Recursive-Descent AST Parser & Expansion Engine
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpKind {
    Semi,      // ;
    And,       // &&
    Or,        // ||
    Pipe,      // |
    OutTrunc,  // >
    OutAppend, // >>
    InFile,    // <
    HereStr,   // <<<
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Op(OpKind),
}

fn lex(input: &str) -> Result<Vec<Token>, &'static str> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens: Vec<Token> = Vec::new();
    let mut in_double_bracket = false;

    while i < len {
        let b = bytes[i];
        if b == b' ' || b == b'\t' {
            i += 1;
            continue;
        }
        if b == b'\n' || b == b'\r' {
            if !matches!(tokens.last(), None | Some(Token::Op(OpKind::Semi))) {
                tokens.push(Token::Op(OpKind::Semi));
            }
            i += 1;
            continue;
        }
        if b == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Handle shell operators (except && and || inside [[ ... ]]).
        if !in_double_bracket {
            if b == b';' {
                tokens.push(Token::Op(OpKind::Semi));
                i += 1;
                continue;
            }
            if b == b'&' && i + 1 < len && bytes[i + 1] == b'&' {
                tokens.push(Token::Op(OpKind::And));
                i += 2;
                continue;
            }
            if b == b'|' {
                if i + 1 < len && bytes[i + 1] == b'|' {
                    tokens.push(Token::Op(OpKind::Or));
                    i += 2;
                } else {
                    tokens.push(Token::Op(OpKind::Pipe));
                    i += 1;
                }
                continue;
            }
            if b == b'>' {
                if i + 1 < len && bytes[i + 1] == b'>' {
                    tokens.push(Token::Op(OpKind::OutAppend));
                    i += 2;
                } else {
                    tokens.push(Token::Op(OpKind::OutTrunc));
                    i += 1;
                }
                continue;
            }
            if b == b'<' {
                if i + 2 < len && bytes[i + 1] == b'<' && bytes[i + 2] == b'<' {
                    tokens.push(Token::Op(OpKind::HereStr));
                    i += 3;
                } else {
                    tokens.push(Token::Op(OpKind::InFile));
                    i += 1;
                }
                continue;
            }
        } else if b == b';' {
            in_double_bracket = false;
            tokens.push(Token::Op(OpKind::Semi));
            i += 1;
            continue;
        }

        // Parse a word token preserving quotes, backslash escapes, $((...)), and ${...}.
        let start = i;
        let mut in_single = false;
        let mut in_double = false;
        let mut arith_depth = 0usize;
        let mut brace_depth = 0usize;

        while i < len {
            let c = bytes[i];
            if in_single {
                if c == b'\'' {
                    in_single = false;
                }
                i += 1;
                continue;
            }
            if c == b'\\' {
                i += 1;
                if i < len {
                    i += 1;
                }
                continue;
            }
            if c == b'$' && i + 2 < len && bytes[i + 1] == b'(' && bytes[i + 2] == b'(' {
                arith_depth += 1;
                i += 3;
                continue;
            }
            if arith_depth > 0 {
                if c == b'(' {
                    arith_depth += 1;
                    i += 1;
                } else if c == b')' {
                    if arith_depth == 1 && i + 1 < len && bytes[i + 1] == b')' {
                        arith_depth = 0;
                        i += 2;
                    } else {
                        arith_depth = arith_depth.saturating_sub(1);
                        i += 1;
                    }
                } else {
                    i += 1;
                }
                continue;
            }
            if c == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                brace_depth += 1;
                i += 2;
                continue;
            }
            if brace_depth > 0 {
                if c == b'{' {
                    brace_depth += 1;
                } else if c == b'}' {
                    brace_depth -= 1;
                }
                i += 1;
                continue;
            }
            if in_double {
                if c == b'"' {
                    in_double = false;
                }
                i += 1;
                continue;
            }
            if c == b'\'' {
                in_single = true;
                i += 1;
                continue;
            }
            if c == b'"' {
                in_double = true;
                i += 1;
                continue;
            }
            if c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' || c == b';' {
                break;
            }
            if !in_double_bracket && matches!(c, b'|' | b'>' | b'<') {
                break;
            }
            if !in_double_bracket && c == b'&' && i + 1 < len && bytes[i + 1] == b'&' {
                break;
            }
            i += 1;
        }

        if in_single || in_double {
            return Err("unterminated quote");
        }
        if arith_depth > 0 {
            return Err("unterminated $((...))");
        }
        if brace_depth > 0 {
            return Err("unterminated ${...}");
        }

        let word = &input[start..i];
        if word == "[[" {
            in_double_bracket = true;
        } else if word == "]]" {
            in_double_bracket = false;
        }
        tokens.push(Token::Word(String::from(word)));
    }

    Ok(tokens)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListOp {
    Seq,
    And,
    Or,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RedirKind {
    OutTrunc,
    OutAppend,
    InFile,
    HereStr,
}

struct Redir {
    kind: RedirKind,
    target: String,
}

struct SimpleCmd {
    assignments: Vec<(String, String)>,
    words: Vec<String>,
    redirs: Vec<Redir>,
}

enum Node {
    Pipeline(Vec<SimpleCmd>),
    List(Vec<(Option<ListOp>, Node)>),
    If {
        branches: Vec<(Box<Node>, Box<Node>)>,
        else_body: Option<Box<Node>>,
    },
    For {
        var: String,
        items: Vec<String>,
        body: Box<Node>,
    },
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Self { tokens, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.tokens.len()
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

    fn skip_semis(&mut self) {
        while matches!(self.peek(), Some(Token::Op(OpKind::Semi))) {
            self.pos += 1;
        }
    }

    fn is_stop_word(&self, stop_words: &[&str]) -> bool {
        match self.peek_word() {
            Some(w) => stop_words.iter().any(|&sw| sw == w),
            None => false,
        }
    }

    fn parse_list(
        &mut self,
        stop_words: &[&str],
        depth: usize,
    ) -> Result<Option<Node>, &'static str> {
        if depth > MAX_PARSE_DEPTH {
            return Err("nesting depth exceeded");
        }
        self.skip_semis();
        if self.is_eof() || self.is_stop_word(stop_words) {
            return Ok(None);
        }

        let first = self.parse_stmt(stop_words, depth)?;
        let mut items: Vec<(Option<ListOp>, Node)> = vec![(None, first)];

        loop {
            let op = match self.peek() {
                Some(Token::Op(OpKind::Semi)) => {
                    self.pos += 1;
                    self.skip_semis();
                    if self.is_eof() || self.is_stop_word(stop_words) {
                        break;
                    }
                    ListOp::Seq
                }
                Some(Token::Op(OpKind::And)) => {
                    self.pos += 1;
                    ListOp::And
                }
                Some(Token::Op(OpKind::Or)) => {
                    self.pos += 1;
                    ListOp::Or
                }
                _ => break,
            };
            if self.is_eof() || self.is_stop_word(stop_words) {
                if op != ListOp::Seq {
                    return Err("expected command after operator");
                }
                break;
            }
            let next = self.parse_stmt(stop_words, depth)?;
            items.push((Some(op), next));
        }

        if items.len() == 1 {
            Ok(Some(items.remove(0).1))
        } else {
            Ok(Some(Node::List(items)))
        }
    }

    fn parse_stmt(&mut self, stop_words: &[&str], depth: usize) -> Result<Node, &'static str> {
        match self.peek_word() {
            Some("if") => self.parse_if(depth + 1),
            Some("for") => self.parse_for(depth + 1),
            _ => self.parse_pipeline(stop_words),
        }
    }

    fn parse_if(&mut self, depth: usize) -> Result<Node, &'static str> {
        if depth > MAX_PARSE_DEPTH {
            return Err("nesting depth exceeded");
        }
        // Consume "if"
        self.pos += 1;
        let mut branches: Vec<(Box<Node>, Box<Node>)> = Vec::new();
        let mut else_body: Option<Box<Node>> = None;

        loop {
            let cond = self
                .parse_list(&["then"], depth)?
                .ok_or("missing condition in if")?;
            if self.peek_word() != Some("then") {
                return Err("expected 'then'");
            }
            self.pos += 1;
            let body = self
                .parse_list(&["elif", "else", "fi"], depth)?
                .ok_or("missing body after then")?;
            branches.push((Box::new(cond), Box::new(body)));

            match self.peek_word() {
                Some("elif") => {
                    self.pos += 1;
                }
                Some("else") => {
                    self.pos += 1;
                    let eb = self
                        .parse_list(&["fi"], depth)?
                        .ok_or("missing body after else")?;
                    else_body = Some(Box::new(eb));
                    if self.peek_word() != Some("fi") {
                        return Err("expected 'fi'");
                    }
                    self.pos += 1;
                    break;
                }
                Some("fi") => {
                    self.pos += 1;
                    break;
                }
                _ => return Err("expected 'fi'"),
            }
        }

        Ok(Node::If {
            branches,
            else_body,
        })
    }

    fn parse_for(&mut self, depth: usize) -> Result<Node, &'static str> {
        if depth > MAX_PARSE_DEPTH {
            return Err("nesting depth exceeded");
        }
        // Consume "for"
        self.pos += 1;
        let var = match self.peek_word() {
            Some(w) if is_valid_var_name(w) => {
                let s = String::from(w);
                self.pos += 1;
                s
            }
            _ => return Err("expected valid variable name after 'for'"),
        };

        let mut items: Vec<String> = Vec::new();
        if self.peek_word() == Some("in") {
            self.pos += 1;
            while let Some(tok) = self.peek() {
                match tok {
                    Token::Op(OpKind::Semi) => {
                        self.pos += 1;
                        break;
                    }
                    Token::Word(w) if w == "do" => break,
                    Token::Word(w) => {
                        items.push(w.clone());
                        self.pos += 1;
                    }
                    _ => return Err("unexpected operator in 'for' item list"),
                }
            }
        } else if matches!(self.peek(), Some(Token::Op(OpKind::Semi))) {
            self.pos += 1;
        }
        self.skip_semis();

        if self.peek_word() != Some("do") {
            return Err("expected 'do' in for loop");
        }
        self.pos += 1;
        let body = self
            .parse_list(&["done"], depth)?
            .ok_or("missing body in for loop")?;
        if self.peek_word() != Some("done") {
            return Err("expected 'done' in for loop");
        }
        self.pos += 1;

        Ok(Node::For {
            var,
            items,
            body: Box::new(body),
        })
    }

    fn parse_pipeline(&mut self, stop_words: &[&str]) -> Result<Node, &'static str> {
        let mut stages: Vec<SimpleCmd> = Vec::new();
        stages.push(self.parse_simple_cmd(stop_words)?);
        while matches!(self.peek(), Some(Token::Op(OpKind::Pipe))) {
            self.pos += 1;
            stages.push(self.parse_simple_cmd(stop_words)?);
        }
        Ok(Node::Pipeline(stages))
    }

    fn parse_simple_cmd(&mut self, stop_words: &[&str]) -> Result<SimpleCmd, &'static str> {
        let mut assignments: Vec<(String, String)> = Vec::new();
        let mut words: Vec<String> = Vec::new();
        let mut redirs: Vec<Redir> = Vec::new();

        while let Some(tok) = self.peek() {
            match tok {
                Token::Op(OpKind::Semi | OpKind::And | OpKind::Or | OpKind::Pipe) => break,
                Token::Op(OpKind::OutTrunc) => {
                    self.pos += 1;
                    let target = self.expect_word("expected redirection path after '>'")?;
                    redirs.push(Redir {
                        kind: RedirKind::OutTrunc,
                        target,
                    });
                }
                Token::Op(OpKind::OutAppend) => {
                    self.pos += 1;
                    let target = self.expect_word("expected redirection path after '>>'")?;
                    redirs.push(Redir {
                        kind: RedirKind::OutAppend,
                        target,
                    });
                }
                Token::Op(OpKind::InFile) => {
                    self.pos += 1;
                    let target = self.expect_word("expected redirection path after '<'")?;
                    redirs.push(Redir {
                        kind: RedirKind::InFile,
                        target,
                    });
                }
                Token::Op(OpKind::HereStr) => {
                    self.pos += 1;
                    let target = self.expect_word("expected word after '<<<'")?;
                    redirs.push(Redir {
                        kind: RedirKind::HereStr,
                        target,
                    });
                }
                Token::Word(w) => {
                    if words.is_empty() && assignments.is_empty() && stop_words.contains(&w.as_str())
                    {
                        break;
                    }
                    if words.is_empty() {
                        if let Some((k, v)) = split_assignment(w) {
                            assignments.push((k, v));
                            self.pos += 1;
                            continue;
                        }
                    }
                    words.push(w.clone());
                    self.pos += 1;
                }
            }
        }

        if words.is_empty() && assignments.is_empty() && redirs.is_empty() {
            return Err("empty command");
        }
        Ok(SimpleCmd {
            assignments,
            words,
            redirs,
        })
    }

    fn expect_word(&mut self, err: &'static str) -> Result<String, &'static str> {
        match self.peek() {
            Some(Token::Word(w)) => {
                let s = w.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => Err(err),
        }
    }
}

fn is_valid_var_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

fn split_assignment(raw: &str) -> Option<(String, String)> {
    let eq = raw.find('=')?;
    let name = &raw[..eq];
    if is_valid_var_name(name) {
        Some((String::from(name), String::from(&raw[eq + 1..])))
    } else {
        None
    }
}

/// Expands a raw shell word: quotes (`'...'`, `"..."`), `\` escapes, leading `~`,
/// `$VAR`, `${VAR}`, `${VAR:-def}`, `${#VAR}`, `$?`, and `$((expr))`.
fn expand_word(raw: &str, state: &ArmShellState) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = String::new();
    let mut i = 0usize;

    // Leading unquoted tilde expansion (`~` or `~/...`).
    if raw == "~" {
        return String::from(state.home_dir());
    }
    if bytes.len() >= 2 && bytes[0] == b'~' && bytes[1] == b'/' {
        out.push_str(state.home_dir().trim_end_matches('/'));
        i = 1;
    }

    let mut in_single = false;
    let mut in_double = false;

    while i < len {
        let c = bytes[i];
        if in_single {
            if c == b'\'' {
                in_single = false;
            } else {
                out.push(c as char);
            }
            i += 1;
            continue;
        }
        if c == b'\\' {
            if in_double {
                if i + 1 < len {
                    let next = bytes[i + 1];
                    if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                        out.push(next as char);
                        i += 2;
                        continue;
                    }
                }
                out.push('\\');
                i += 1;
                continue;
            } else {
                i += 1;
                if i < len {
                    out.push(bytes[i] as char);
                    i += 1;
                }
                continue;
            }
        }
        if in_double {
            if c == b'"' {
                in_double = false;
                i += 1;
                continue;
            }
            if c == b'$' {
                let (val, consumed) = expand_dollar(&raw[i..], state);
                out.push_str(&val);
                i += consumed;
                continue;
            }
            out.push(c as char);
            i += 1;
            continue;
        }

        if c == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if c == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if c == b'$' {
            let (val, consumed) = expand_dollar(&raw[i..], state);
            out.push_str(&val);
            i += consumed;
            continue;
        }
        out.push(c as char);
        i += 1;
    }

    out
}

fn expand_dollar(slice: &str, state: &ArmShellState) -> (String, usize) {
    let bytes = slice.as_bytes();
    if bytes.len() < 2 {
        return (String::from("$"), 1);
    }

    // Arithmetic expansion: $((expr))
    if bytes.len() >= 3 && bytes[1] == b'(' && bytes[2] == b'(' {
        let mut depth = 1usize;
        let mut idx = 3usize;
        while idx < bytes.len() {
            if bytes[idx] == b'(' {
                depth += 1;
                idx += 1;
            } else if bytes[idx] == b')' {
                if depth == 1 && idx + 1 < bytes.len() && bytes[idx + 1] == b')' {
                    let inner = &slice[3..idx];
                    let val = eval_arith(inner, state);
                    return (format!("{}", val), idx + 2);
                }
                depth = depth.saturating_sub(1);
                idx += 1;
            } else {
                idx += 1;
            }
        }
        return (String::from(slice), bytes.len());
    }

    // Braced parameter expansion: ${VAR}, ${#VAR}, ${VAR:-def}, ${VAR-def}, ${VAR:+alt}
    if bytes[1] == b'{' {
        let mut depth = 1usize;
        let mut idx = 2usize;
        while idx < bytes.len() && depth > 0 {
            if bytes[idx] == b'{' {
                depth += 1;
            } else if bytes[idx] == b'}' {
                depth -= 1;
                if depth == 0 {
                    let inner = &slice[2..idx];
                    let val = expand_braced(inner, state);
                    return (val, idx + 1);
                }
            }
            idx += 1;
        }
        return (String::from(slice), bytes.len());
    }

    // Special parameters: $?, $$, $#
    match bytes[1] {
        b'?' => return (format!("{}", state.last_exit), 2),
        b'$' => return (String::from("1"), 2),
        b'#' => return (String::from("0"), 2),
        _ => {}
    }

    // Simple $VAR
    if bytes[1].is_ascii_alphabetic() || bytes[1] == b'_' {
        let mut end = 2usize;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        let name = &slice[1..end];
        let val = lookup_var(name, state).unwrap_or_default();
        return (val, end);
    }

    (String::from("$"), 1)
}

fn expand_braced(inner: &str, state: &ArmShellState) -> String {
    if let Some(name) = inner.strip_prefix('#') {
        if name == "?" {
            return format!("{}", format!("{}", state.last_exit).len());
        }
        let val = lookup_var(name, state).unwrap_or_default();
        return format!("{}", val.chars().count());
    }
    if let Some(pos) = inner.find(":-") {
        let name = &inner[..pos];
        let def = &inner[pos + 2..];
        match lookup_var(name, state) {
            Some(v) if !v.is_empty() => return v,
            _ => return expand_word(def, state),
        }
    }
    if let Some(pos) = inner.find(":+") {
        let name = &inner[..pos];
        let alt = &inner[pos + 2..];
        match lookup_var(name, state) {
            Some(v) if !v.is_empty() => return expand_word(alt, state),
            _ => return String::new(),
        }
    }
    if let Some(pos) = inner.find('-') {
        let name = &inner[..pos];
        let def = &inner[pos + 1..];
        match lookup_var(name, state) {
            Some(v) => return v,
            None => return expand_word(def, state),
        }
    }
    if inner == "?" {
        return format!("{}", state.last_exit);
    }
    lookup_var(inner, state).unwrap_or_default()
}

fn lookup_var(name: &str, state: &ArmShellState) -> Option<String> {
    if name == "PWD" {
        return Some(state.cwd.clone());
    }
    if name == "OLDPWD" {
        return Some(state.prev_cwd.clone());
    }
    state.env.get(name).cloned()
}

// Pure-integer recursive-descent evaluator for $((expr)).
struct ArithParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    state: &'a ArmShellState,
}

fn eval_arith(expr: &str, state: &ArmShellState) -> i64 {
    let mut p = ArithParser {
        bytes: expr.as_bytes(),
        pos: 0,
        state,
    };
    p.parse_ternary(0)
}

impl<'a> ArithParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn starts_with(&self, s: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(s)
    }

    fn parse_ternary(&mut self, depth: usize) -> i64 {
        if depth > 32 {
            return 0;
        }
        let cond = self.parse_log_or(depth + 1);
        self.skip_ws();
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'?' {
            self.pos += 1;
            let t_val = self.parse_ternary(depth + 1);
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b':' {
                self.pos += 1;
                let f_val = self.parse_ternary(depth + 1);
                return if cond != 0 { t_val } else { f_val };
            }
            return t_val;
        }
        cond
    }

    fn parse_log_or(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_log_and(depth);
        loop {
            self.skip_ws();
            if self.starts_with(b"||") {
                self.pos += 2;
                let rhs = self.parse_log_and(depth);
                lhs = if lhs != 0 || rhs != 0 { 1 } else { 0 };
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_log_and(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_bit_or(depth);
        loop {
            self.skip_ws();
            if self.starts_with(b"&&") {
                self.pos += 2;
                let rhs = self.parse_bit_or(depth);
                lhs = if lhs != 0 && rhs != 0 { 1 } else { 0 };
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_bit_or(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_bit_xor(depth);
        loop {
            self.skip_ws();
            if self.pos < self.bytes.len()
                && self.bytes[self.pos] == b'|'
                && !self.starts_with(b"||")
            {
                self.pos += 1;
                lhs |= self.parse_bit_xor(depth);
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_bit_xor(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_bit_and(depth);
        loop {
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'^' {
                self.pos += 1;
                lhs ^= self.parse_bit_and(depth);
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_bit_and(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_eq(depth);
        loop {
            self.skip_ws();
            if self.pos < self.bytes.len()
                && self.bytes[self.pos] == b'&'
                && !self.starts_with(b"&&")
            {
                self.pos += 1;
                lhs &= self.parse_eq(depth);
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_eq(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_rel(depth);
        loop {
            self.skip_ws();
            if self.starts_with(b"==") {
                self.pos += 2;
                let rhs = self.parse_rel(depth);
                lhs = if lhs == rhs { 1 } else { 0 };
            } else if self.starts_with(b"!=") {
                self.pos += 2;
                let rhs = self.parse_rel(depth);
                lhs = if lhs != rhs { 1 } else { 0 };
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_rel(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_shift(depth);
        loop {
            self.skip_ws();
            if self.starts_with(b"<=") {
                self.pos += 2;
                lhs = if lhs <= self.parse_shift(depth) { 1 } else { 0 };
            } else if self.starts_with(b">=") {
                self.pos += 2;
                lhs = if lhs >= self.parse_shift(depth) { 1 } else { 0 };
            } else if self.pos < self.bytes.len()
                && self.bytes[self.pos] == b'<'
                && !self.starts_with(b"<<")
            {
                self.pos += 1;
                lhs = if lhs < self.parse_shift(depth) { 1 } else { 0 };
            } else if self.pos < self.bytes.len()
                && self.bytes[self.pos] == b'>'
                && !self.starts_with(b">>")
            {
                self.pos += 1;
                lhs = if lhs > self.parse_shift(depth) { 1 } else { 0 };
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_shift(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_add(depth);
        loop {
            self.skip_ws();
            if self.starts_with(b"<<") {
                self.pos += 2;
                let rhs = (self.parse_add(depth) & 63) as u32;
                lhs = lhs.wrapping_shl(rhs);
            } else if self.starts_with(b">>") {
                self.pos += 2;
                let rhs = (self.parse_add(depth) & 63) as u32;
                lhs = lhs.wrapping_shr(rhs);
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_add(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_mul(depth);
        loop {
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'+' {
                self.pos += 1;
                lhs = lhs.wrapping_add(self.parse_mul(depth));
            } else if self.pos < self.bytes.len() && self.bytes[self.pos] == b'-' {
                self.pos += 1;
                lhs = lhs.wrapping_sub(self.parse_mul(depth));
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_mul(&mut self, depth: usize) -> i64 {
        let mut lhs = self.parse_unary(depth);
        loop {
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'*' {
                self.pos += 1;
                lhs = lhs.wrapping_mul(self.parse_unary(depth));
            } else if self.pos < self.bytes.len() && self.bytes[self.pos] == b'/' {
                self.pos += 1;
                let rhs = self.parse_unary(depth);
                lhs = if rhs == 0 { 0 } else { lhs.wrapping_div(rhs) };
            } else if self.pos < self.bytes.len() && self.bytes[self.pos] == b'%' {
                self.pos += 1;
                let rhs = self.parse_unary(depth);
                lhs = if rhs == 0 { 0 } else { lhs.wrapping_rem(rhs) };
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_unary(&mut self, depth: usize) -> i64 {
        if depth > 32 {
            return 0;
        }
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return 0;
        }
        match self.bytes[self.pos] {
            b'+' => {
                self.pos += 1;
                self.parse_unary(depth + 1)
            }
            b'-' => {
                self.pos += 1;
                self.parse_unary(depth + 1).wrapping_neg()
            }
            b'!' => {
                self.pos += 1;
                if self.parse_unary(depth + 1) == 0 { 1 } else { 0 }
            }
            b'~' => {
                self.pos += 1;
                !self.parse_unary(depth + 1)
            }
            _ => self.parse_primary(depth + 1),
        }
    }

    fn parse_primary(&mut self, depth: usize) -> i64 {
        if depth > 32 {
            return 0;
        }
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return 0;
        }
        if self.bytes[self.pos] == b'(' {
            self.pos += 1;
            let val = self.parse_ternary(depth + 1);
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b')' {
                self.pos += 1;
            }
            return val;
        }
        if self.bytes[self.pos] == b'$' {
            self.pos += 1;
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'?' {
                self.pos += 1;
                return self.state.last_exit as i64;
            }
        }
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphabetic() || self.bytes[self.pos] == b'_')
        {
            let start = self.pos;
            while self.pos < self.bytes.len()
                && (self.bytes[self.pos].is_ascii_alphanumeric() || self.bytes[self.pos] == b'_')
            {
                self.pos += 1;
            }
            let name = core::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("");
            let val = lookup_var(name, self.state).unwrap_or_default();
            return parse_i64_flexible(val.trim()).unwrap_or(0);
        }
        if self.bytes[self.pos].is_ascii_digit() {
            let start = self.pos;
            if self.starts_with(b"0x") || self.starts_with(b"0X") {
                self.pos += 2;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_hexdigit() {
                    self.pos += 1;
                }
            } else {
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                    self.pos += 1;
                }
            }
            let num_str = core::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("0");
            return parse_i64_flexible(num_str).unwrap_or(0);
        }
        0
    }
}

fn parse_i64_flexible(s: &str) -> Option<i64> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()
    } else if let Some(neg_hex) = t.strip_prefix("-0x").or_else(|| t.strip_prefix("-0X")) {
        i64::from_str_radix(neg_hex, 16).ok().map(|v| v.wrapping_neg())
    } else {
        t.parse::<i64>().ok()
    }
}

// ---------------------------------------------------------------------------
// 3. AST Evaluator, Pipelines, Redirections & Dispatch
// ---------------------------------------------------------------------------

fn eval_node<F>(
    state: &mut ArmShellState,
    node: &Node,
    stdin: Option<&str>,
    in_pipeline: bool,
    hw_fallback: &mut F,
    depth: usize,
) -> (String, i32)
where
    F: FnMut(&str, &[String]) -> Option<(String, i32)>,
{
    if depth > MAX_PARSE_DEPTH {
        return (String::from("wsh: recursion limit exceeded\n"), 1);
    }
    match node {
        Node::List(items) => {
            let mut out = String::new();
            let mut last_code = 0i32;
            for (op, sub) in items {
                let run = match op {
                    None | Some(ListOp::Seq) => true,
                    Some(ListOp::And) => last_code == 0,
                    Some(ListOp::Or) => last_code != 0,
                };
                if run {
                    let (sub_out, code) =
                        eval_node(state, sub, stdin, in_pipeline, hw_fallback, depth + 1);
                    out.push_str(&sub_out);
                    last_code = code;
                    state.last_exit = code;
                }
            }
            (out, last_code)
        }
        Node::If {
            branches,
            else_body,
        } => {
            let mut out = String::new();
            for (cond, body) in branches {
                let (c_out, c_code) = eval_node(state, cond, stdin, false, hw_fallback, depth + 1);
                out.push_str(&c_out);
                state.last_exit = c_code;
                if c_code == 0 {
                    let (b_out, b_code) =
                        eval_node(state, body, stdin, in_pipeline, hw_fallback, depth + 1);
                    out.push_str(&b_out);
                    return (out, b_code);
                }
            }
            if let Some(eb) = else_body {
                let (e_out, e_code) =
                    eval_node(state, eb, stdin, in_pipeline, hw_fallback, depth + 1);
                out.push_str(&e_out);
                (out, e_code)
            } else {
                (out, 0)
            }
        }
        Node::For { var, items, body } => {
            let mut expanded_items: Vec<String> = Vec::new();
            for raw in items {
                let is_quoted = raw.contains('\'') || raw.contains('"');
                let val = expand_word(raw, state);
                if is_quoted {
                    expanded_items.push(val);
                } else {
                    for part in val.split_ascii_whitespace() {
                        expanded_items.push(String::from(part));
                    }
                }
            }
            let mut out = String::new();
            let mut last_code = 0i32;
            for item in expanded_items {
                state.env.insert(var.clone(), item);
                let (b_out, code) =
                    eval_node(state, body, stdin, in_pipeline, hw_fallback, depth + 1);
                out.push_str(&b_out);
                last_code = code;
                state.last_exit = code;
            }
            (out, last_code)
        }
        Node::Pipeline(stages) => {
            let multi = stages.len() > 1 || in_pipeline;
            let mut cur_stdin: Option<String> = stdin.map(String::from);
            let mut last_code = 0i32;

            for (idx, cmd) in stages.iter().enumerate() {
                let is_last = idx + 1 == stages.len();
                let (stage_out, code) = eval_simple_cmd(
                    state,
                    cmd,
                    cur_stdin.as_deref(),
                    multi,
                    hw_fallback,
                    0,
                );
                last_code = code;
                state.last_exit = code;
                if is_last {
                    return (stage_out, last_code);
                }
                cur_stdin = Some(stage_out);
            }
            (String::new(), last_code)
        }
    }
}

fn eval_simple_cmd<F>(
    state: &mut ArmShellState,
    cmd: &SimpleCmd,
    inherited_stdin: Option<&str>,
    in_pipeline: bool,
    hw_fallback: &mut F,
    alias_depth: usize,
) -> (String, i32)
where
    F: FnMut(&str, &[String]) -> Option<(String, i32)>,
{
    // Pure variable assignment (no command words).
    if cmd.words.is_empty() {
        for (k, raw_v) in &cmd.assignments {
            let val = expand_word(raw_v, state);
            state.env.insert(k.clone(), val);
        }
        return (String::new(), 0);
    }

    // Alias expansion on unquoted first word.
    if alias_depth < MAX_ALIAS_DEPTH {
        let first_raw = &cmd.words[0];
        if !first_raw.contains('\'') && !first_raw.contains('"') && !first_raw.contains('\\') {
            if let Some(alias_val) = state.aliases.get(first_raw).cloned() {
                if let Ok(alias_tokens) = lex(&alias_val) {
                    let mut new_words: Vec<String> = Vec::new();
                    let mut all_words = true;
                    for t in alias_tokens {
                        if let Token::Word(w) = t {
                            new_words.push(w);
                        } else {
                            all_words = false;
                            break;
                        }
                    }
                    if all_words && !new_words.is_empty() && new_words[0] != *first_raw {
                        new_words.extend_from_slice(&cmd.words[1..]);
                        let aliased = SimpleCmd {
                            assignments: cmd.assignments.clone(),
                            words: new_words,
                            redirs: cmd
                                .redirs
                                .iter()
                                .map(|r| Redir {
                                    kind: r.kind,
                                    target: r.target.clone(),
                                })
                                .collect(),
                        };
                        return eval_simple_cmd(
                            state,
                            &aliased,
                            inherited_stdin,
                            in_pipeline,
                            hw_fallback,
                            alias_depth + 1,
                        );
                    }
                }
            }
        }
    }

    // Process input redirections (`<` and `<<<`) and note output redirections.
    let mut redir_stdin: Option<String> = None;
    let mut out_redirs: Vec<(RedirKind, String)> = Vec::new();
    for r in &cmd.redirs {
        let expanded_target = expand_word(&r.target, state);
        match r.kind {
            RedirKind::InFile => {
                let abs = state.resolve(&expanded_target);
                match vfs::read(&abs) {
                    Some(bytes) => {
                        redir_stdin = Some(String::from_utf8_lossy(&bytes).into_owned());
                    }
                    None => {
                        return (
                            format!("wsh: {}: No such file or directory\n", expanded_target),
                            1,
                        );
                    }
                }
            }
            RedirKind::HereStr => {
                let mut s = expanded_target;
                s.push('\n');
                redir_stdin = Some(s);
            }
            RedirKind::OutTrunc | RedirKind::OutAppend => {
                out_redirs.push((r.kind, expanded_target));
            }
        }
    }

    let eff_stdin = redir_stdin.as_deref().or(inherited_stdin);
    let has_out_redir = !out_redirs.is_empty();
    let is_streamed = in_pipeline || has_out_redir;

    // Expand command words.
    let expanded: Vec<String> = cmd.words.iter().map(|w| expand_word(w, state)).collect();
    let prog = expanded[0].as_str();
    let args = &expanded[1..];

    // Apply temporary prefix assignments (e.g. `FOO=1 env`).
    let mut saved_env: Vec<(String, Option<String>)> = Vec::new();
    for (k, raw_v) in &cmd.assignments {
        let val = expand_word(raw_v, state);
        let prev = state.env.insert(k.clone(), val);
        saved_env.push((k.clone(), prev));
    }

    let (stdout, code) = dispatch_command(state, prog, args, eff_stdin, is_streamed, hw_fallback);

    // Restore temporary prefix assignments.
    for (k, prev) in saved_env.into_iter().rev() {
        match prev {
            Some(v) => {
                state.env.insert(k, v);
            }
            None => {
                state.env.remove(&k);
            }
        }
    }

    // Apply output redirections (`>` / `>>`).
    if !out_redirs.is_empty() {
        for (kind, target) in out_redirs {
            let abs = state.resolve(&target);
            if abs == "/dev/null" {
                continue;
            }
            let res = match kind {
                RedirKind::OutTrunc => vfs::write(&abs, stdout.as_bytes()),
                RedirKind::OutAppend => vfs::append(&abs, stdout.as_bytes()),
                _ => Ok(0),
            };
            if let Err(err) = res {
                return (format!("wsh: {}: {}\n", target, err), 1);
            }
        }
        return (String::new(), code);
    }

    (stdout, code)
}

fn dispatch_command<F>(
    state: &mut ArmShellState,
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    is_streamed: bool,
    hw_fallback: &mut F,
) -> (String, i32)
where
    F: FnMut(&str, &[String]) -> Option<(String, i32)>,
{
    // 1. Shell builtins
    if let Some(res) = dispatch_builtin(state, prog, args) {
        return res;
    }
    // 2. Filesystem & path utilities
    if let Some(res) = dispatch_fs(state, prog, args, stdin, is_streamed) {
        return res;
    }
    // 3. Text processing & cryptographic hash utilities
    if let Some(res) = dispatch_text_hash(state, prog, args, stdin) {
        return res;
    }
    // 4. Linux + macOS system & network utilities
    if let Some(res) = dispatch_sys_net(state, prog, args) {
        return res;
    }
    // 5. Native ARM64 bare-metal hardware commands (`cpuinfo`, `irq`, `blk`, `net`, `gui`, `poweroff`, ...)
    if let Some(res) = hw_fallback(prog, args) {
        return res;
    }

    (
        format!("wsh-arm64: unknown command '{}' (type 'help')\n", prog),
        127,
    )
}

// ---------------------------------------------------------------------------
// 4. Shell Builtins
// ---------------------------------------------------------------------------

const BUILTIN_NAMES: &[&str] = &[
    "cd", "pwd", "pushd", "popd", "dirs", "export", "unset", "env", "printenv", "alias",
    "unalias", "history", "which", "type", "true", "false", "test", "[", "[[", "echo", "printf",
];

const COMPAT_CMD_NAMES: &[&str] = &[
    "ls", "cat", "mkdir", "rmdir", "touch", "cp", "mv", "rm", "stat", "du", "df", "find",
    "basename", "dirname", "realpath", "tee", "head", "tail", "wc", "grep", "sort", "uniq", "tr",
    "cut", "sed", "base64", "shasum", "sha256sum", "md5sum", "md5", "seq", "expr", "uname",
    "whoami", "id", "hostname", "arch", "nproc", "uptime", "date", "free", "ps", "sw_vers",
    "sysctl", "vm_stat", "diskutil", "ifconfig", "ip",
];

const ARM_HW_CMD_NAMES: &[&str] = &[
    "help", "cpuinfo", "timer", "irq", "heap", "edit", "nano", "editor", "blk", "net", "mmu",
    "mmulive", "el0", "el0live", "dtb", "soc", "coretest", "virtio", "ui", "gui", "sha256",
    "poweroff", "shutdown", "exit",
];

fn dispatch_builtin(
    state: &mut ArmShellState,
    prog: &str,
    args: &[String],
) -> Option<(String, i32)> {
    match prog {
        "cd" => Some(cmd_cd(state, args)),
        "pwd" => Some((format!("{}\n", state.cwd), 0)),
        "pushd" => Some(cmd_pushd(state, args)),
        "popd" => Some(cmd_popd(state)),
        "dirs" => Some(cmd_dirs(state, args)),
        "export" => Some(cmd_export(state, args)),
        "unset" => {
            for k in args {
                state.env.remove(k);
            }
            Some((String::new(), 0))
        }
        "env" => Some(cmd_env(state)),
        "printenv" => Some(cmd_printenv(state, args)),
        "alias" => Some(cmd_alias(state, args)),
        "unalias" => Some(cmd_unalias(state, args)),
        "history" => Some(cmd_history(state, args)),
        "which" => Some(cmd_which(state, args)),
        "type" => Some(cmd_type(state, args)),
        "true" => Some((String::new(), 0)),
        "false" => Some((String::new(), 1)),
        "test" => Some(cmd_test(state, args, TestMode::Test)),
        "[" => Some(cmd_test(state, args, TestMode::SingleBracket)),
        "[[" => Some(cmd_test(state, args, TestMode::DoubleBracket)),
        "echo" => Some(cmd_echo(args)),
        "printf" => Some(cmd_printf(args)),
        _ => None,
    }
}

fn change_dir(state: &mut ArmShellState, raw: &str) -> Result<String, String> {
    let target = if raw == "-" {
        state.prev_cwd.clone()
    } else {
        state.resolve(raw)
    };
    if !vfs::is_dir(&target) {
        return Err(format!("cd: {}: No such directory\n", raw));
    }
    state.prev_cwd = state.cwd.clone();
    state.cwd = target.clone();
    state
        .env
        .insert(String::from("OLDPWD"), state.prev_cwd.clone());
    state.env.insert(String::from("PWD"), state.cwd.clone());
    Ok(target)
}

fn cmd_cd(state: &mut ArmShellState, args: &[String]) -> (String, i32) {
    let raw = args.first().map(|s| s.as_str()).unwrap_or("~");
    match change_dir(state, raw) {
        Ok(dir) => {
            if raw == "-" {
                (format!("{}\n", dir), 0)
            } else {
                (String::new(), 0)
            }
        }
        Err(e) => (e, 1),
    }
}

fn format_dir_stack(state: &ArmShellState) -> String {
    let mut out = state.cwd.clone();
    for d in state.dir_stack.iter().rev() {
        out.push(' ');
        out.push_str(d);
    }
    out.push('\n');
    out
}

fn cmd_pushd(state: &mut ArmShellState, args: &[String]) -> (String, i32) {
    if args.is_empty() {
        if let Some(top) = state.dir_stack.pop() {
            let old = state.cwd.clone();
            match change_dir(state, &top) {
                Ok(_) => {
                    state.dir_stack.push(old);
                    (format_dir_stack(state), 0)
                }
                Err(e) => {
                    state.dir_stack.push(top);
                    (e, 1)
                }
            }
        } else {
            (String::from("pushd: no other directory\n"), 1)
        }
    } else {
        let old = state.cwd.clone();
        match change_dir(state, &args[0]) {
            Ok(_) => {
                state.dir_stack.push(old);
                (format_dir_stack(state), 0)
            }
            Err(e) => (e, 1),
        }
    }
}

fn cmd_popd(state: &mut ArmShellState) -> (String, i32) {
    if let Some(top) = state.dir_stack.pop() {
        match change_dir(state, &top) {
            Ok(_) => (format_dir_stack(state), 0),
            Err(e) => (e, 1),
        }
    } else {
        (String::from("popd: directory stack empty\n"), 1)
    }
}

fn cmd_dirs(state: &mut ArmShellState, args: &[String]) -> (String, i32) {
    if args.iter().any(|a| a == "-c") {
        state.dir_stack.clear();
        return (String::new(), 0);
    }
    if args.iter().any(|a| a == "-v") {
        let mut out = format!(" 0  {}\n", state.cwd);
        for (idx, d) in state.dir_stack.iter().rev().enumerate() {
            let _ = writeln!(out, " {}  {}", idx + 1, d);
        }
        return (out, 0);
    }
    (format_dir_stack(state), 0)
}

fn cmd_export(state: &mut ArmShellState, args: &[String]) -> (String, i32) {
    if args.is_empty() {
        let mut out = String::new();
        for (k, v) in &state.env {
            let _ = writeln!(out, "export {}=\"{}\"", k, v);
        }
        return (out, 0);
    }
    for a in args {
        if let Some(eq) = a.find('=') {
            let k = &a[..eq];
            let v = &a[eq + 1..];
            if is_valid_var_name(k) {
                state.env.insert(String::from(k), String::from(v));
            } else {
                return (format!("export: '{}': not a valid identifier\n", a), 1);
            }
        } else if is_valid_var_name(a) {
            state.env.entry(a.clone()).or_default();
        } else {
            return (format!("export: '{}': not a valid identifier\n", a), 1);
        }
    }
    (String::new(), 0)
}

fn cmd_env(state: &ArmShellState) -> (String, i32) {
    let mut out = String::new();
    for (k, v) in &state.env {
        let _ = writeln!(out, "{}={}", k, v);
    }
    (out, 0)
}

fn cmd_printenv(state: &ArmShellState, args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return cmd_env(state);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for k in args {
        if let Some(v) = lookup_var(k, state) {
            let _ = writeln!(out, "{}", v);
        } else {
            code = 1;
        }
    }
    (out, code)
}

fn cmd_alias(state: &mut ArmShellState, args: &[String]) -> (String, i32) {
    if args.is_empty() {
        let mut out = String::new();
        for (k, v) in &state.aliases {
            let _ = writeln!(out, "alias {}='{}'", k, v);
        }
        return (out, 0);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for a in args {
        if let Some(eq) = a.find('=') {
            let name = &a[..eq];
            let val = &a[eq + 1..];
            if !name.is_empty() {
                state
                    .aliases
                    .insert(String::from(name), String::from(val));
            }
        } else if let Some(val) = state.aliases.get(a) {
            let _ = writeln!(out, "alias {}='{}'", a, val);
        } else {
            let _ = writeln!(out, "alias: {}: not found", a);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_unalias(state: &mut ArmShellState, args: &[String]) -> (String, i32) {
    if args.iter().any(|a| a == "-a") {
        state.aliases.clear();
        return (String::new(), 0);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for a in args {
        if state.aliases.remove(a).is_none() {
            let _ = writeln!(out, "unalias: {}: not found", a);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_history(state: &mut ArmShellState, args: &[String]) -> (String, i32) {
    if args.iter().any(|a| a == "-c") {
        state.history.clear();
        return (String::new(), 0);
    }
    let mut out = String::new();
    for (idx, entry) in state.history.iter().enumerate() {
        let _ = writeln!(out, "{:4}  {}", idx + 1, entry);
    }
    (out, 0)
}

fn cmd_which(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let mut out = String::new();
    let mut code = 0i32;
    for a in args {
        if let Some(val) = state.aliases.get(a) {
            let _ = writeln!(out, "{}: aliased to {}", a, val);
        } else if BUILTIN_NAMES.contains(&a.as_str()) {
            let _ = writeln!(out, "{}: shell built-in command", a);
        } else if COMPAT_CMD_NAMES.contains(&a.as_str()) || ARM_HW_CMD_NAMES.contains(&a.as_str()) {
            let _ = writeln!(out, "/bin/{}", a);
        } else {
            let _ = writeln!(out, "{} not found", a);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_type(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let mut out = String::new();
    let mut code = 0i32;
    for a in args {
        if let Some(val) = state.aliases.get(a) {
            let _ = writeln!(out, "{} is aliased to `{}'", a, val);
        } else if BUILTIN_NAMES.contains(&a.as_str()) {
            let _ = writeln!(out, "{} is a shell builtin", a);
        } else if COMPAT_CMD_NAMES.contains(&a.as_str()) || ARM_HW_CMD_NAMES.contains(&a.as_str()) {
            let _ = writeln!(out, "{} is /bin/{}", a, a);
        } else {
            let _ = writeln!(out, "type: {}: not found", a);
            code = 1;
        }
    }
    (out, code)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TestMode {
    Test,
    SingleBracket,
    DoubleBracket,
}

fn cmd_test(state: &ArmShellState, args: &[String], mode: TestMode) -> (String, i32) {
    let slice = match mode {
        TestMode::Test => args,
        TestMode::SingleBracket => match args.last() {
            Some(last) if last == "]" => &args[..args.len() - 1],
            _ => return (String::from("[: missing ']'\n"), 2),
        },
        TestMode::DoubleBracket => match args.last() {
            Some(last) if last == "]]" => &args[..args.len() - 1],
            _ => return (String::from("[[: missing ']]'\n"), 2),
        },
    };
    let ok = eval_test_or(state, slice);
    (String::new(), if ok { 0 } else { 1 })
}

fn eval_test_or(state: &ArmShellState, args: &[String]) -> bool {
    if let Some(idx) = args.iter().position(|a| a == "-o" || a == "||") {
        eval_test_and(state, &args[..idx]) || eval_test_or(state, &args[idx + 1..])
    } else {
        eval_test_and(state, args)
    }
}

fn eval_test_and(state: &ArmShellState, args: &[String]) -> bool {
    if let Some(idx) = args.iter().position(|a| a == "-a" || a == "&&") {
        eval_test_primary(state, &args[..idx]) && eval_test_and(state, &args[idx + 1..])
    } else {
        eval_test_primary(state, args)
    }
}

fn eval_test_primary(state: &ArmShellState, args: &[String]) -> bool {
    if args.is_empty() {
        return false;
    }
    if args[0] == "!" {
        return !eval_test_primary(state, &args[1..]);
    }
    if args.len() == 1 {
        return !args[0].is_empty();
    }
    if args.len() == 2 {
        let op = args[0].as_str();
        let val = args[1].as_str();
        return match op {
            "-z" => val.is_empty(),
            "-n" => !val.is_empty(),
            "-e" => vfs::exists(&state.resolve(val)),
            "-f" => vfs::stat(&state.resolve(val))
                .map(|s| !s.is_dir)
                .unwrap_or(false),
            "-d" => vfs::is_dir(&state.resolve(val)),
            "-s" => vfs::stat(&state.resolve(val))
                .map(|s| s.size > 0)
                .unwrap_or(false),
            "-r" => vfs::exists(&state.resolve(val)),
            "-w" => vfs::stat(&state.resolve(val))
                .map(|s| !s.is_proc)
                .unwrap_or(false),
            _ => false,
        };
    }
    if args.len() == 3 {
        let lhs = args[0].as_str();
        let op = args[1].as_str();
        let rhs = args[2].as_str();
        return match op {
            "=" | "==" => lhs == rhs,
            "!=" => lhs != rhs,
            "<" => lhs < rhs,
            ">" => lhs > rhs,
            "-eq" => parse_i64_flexible(lhs)
                .zip(parse_i64_flexible(rhs))
                .map(|(a, b)| a == b)
                .unwrap_or(false),
            "-ne" => parse_i64_flexible(lhs)
                .zip(parse_i64_flexible(rhs))
                .map(|(a, b)| a != b)
                .unwrap_or(false),
            "-lt" => parse_i64_flexible(lhs)
                .zip(parse_i64_flexible(rhs))
                .map(|(a, b)| a < b)
                .unwrap_or(false),
            "-le" => parse_i64_flexible(lhs)
                .zip(parse_i64_flexible(rhs))
                .map(|(a, b)| a <= b)
                .unwrap_or(false),
            "-gt" => parse_i64_flexible(lhs)
                .zip(parse_i64_flexible(rhs))
                .map(|(a, b)| a > b)
                .unwrap_or(false),
            "-ge" => parse_i64_flexible(lhs)
                .zip(parse_i64_flexible(rhs))
                .map(|(a, b)| a >= b)
                .unwrap_or(false),
            _ => false,
        };
    }
    false
}

fn decode_c_escapes(s: &str) -> String {
    let mut out = String::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'n' => out.push('\n'),
                b't' => out.push('\t'),
                b'r' => out.push('\r'),
                b'\\' => out.push('\\'),
                b'0' => out.push('\0'),
                b'a' => out.push('\x07'),
                b'b' => out.push('\x08'),
                other => {
                    out.push('\\');
                    out.push(other as char);
                }
            }
            i += 2;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn cmd_echo(args: &[String]) -> (String, i32) {
    let mut no_newline = false;
    let mut interp_escapes = false;
    let mut idx = 0usize;
    while idx < args.len() {
        let a = args[idx].as_str();
        if a.starts_with('-') && a.len() >= 2 && a[1..].bytes().all(|b| matches!(b, b'n' | b'e' | b'E')) {
            for b in a[1..].bytes() {
                match b {
                    b'n' => no_newline = true,
                    b'e' => interp_escapes = true,
                    b'E' => interp_escapes = false,
                    _ => {}
                }
            }
            idx += 1;
        } else {
            break;
        }
    }

    let joined = args[idx..].join(" ");
    let mut out = if interp_escapes {
        decode_c_escapes(&joined)
    } else {
        joined
    };
    if !no_newline {
        out.push('\n');
    }
    (out, 0)
}

fn cmd_printf(args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return (String::from("printf: usage: printf format [arguments]\n"), 1);
    }
    let fmt_str = args[0].as_str();
    let vals = &args[1..];
    let mut val_idx = 0usize;
    let mut out = String::new();
    let bytes = fmt_str.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'n' => out.push('\n'),
                b't' => out.push('\t'),
                b'r' => out.push('\r'),
                b'\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other as char);
                }
            }
            i += 2;
            continue;
        }
        if bytes[i] == b'%' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'%' {
                out.push('%');
                i += 2;
                continue;
            }
            i += 1;
            let mut left_align = false;
            let mut zero_pad = false;
            while i < bytes.len() && matches!(bytes[i], b'-' | b'0') {
                if bytes[i] == b'-' {
                    left_align = true;
                } else {
                    zero_pad = true;
                }
                i += 1;
            }
            let mut width = 0usize;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                width = width.saturating_mul(10).saturating_add((bytes[i] - b'0') as usize);
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let spec = bytes[i];
            i += 1;
            let arg = vals.get(val_idx).map(|s| s.as_str()).unwrap_or("");
            val_idx += 1;
            let formatted = match spec {
                b's' => String::from(arg),
                b'd' | b'i' => format!("{}", parse_i64_flexible(arg).unwrap_or(0)),
                b'u' => format!("{}", parse_i64_flexible(arg).unwrap_or(0) as u64),
                b'x' => format!("{:x}", parse_i64_flexible(arg).unwrap_or(0) as u64),
                b'X' => format!("{:X}", parse_i64_flexible(arg).unwrap_or(0) as u64),
                b'o' => format!("{:o}", parse_i64_flexible(arg).unwrap_or(0) as u64),
                b'c' => arg.chars().next().map(|c| c.to_string()).unwrap_or_default(),
                other => format!("%{}", other as char),
            };
            if width > formatted.len() {
                let pad_len = width - formatted.len();
                let pad_ch = if zero_pad && !left_align { '0' } else { ' ' };
                if left_align {
                    out.push_str(&formatted);
                    for _ in 0..pad_len {
                        out.push(' ');
                    }
                } else {
                    for _ in 0..pad_len {
                        out.push(pad_ch);
                    }
                    out.push_str(&formatted);
                }
            } else {
                out.push_str(&formatted);
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }

    (out, 0)
}

// ---------------------------------------------------------------------------
// 5. Filesystem & Path Utilities
// ---------------------------------------------------------------------------

fn dispatch_fs(
    state: &ArmShellState,
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    is_streamed: bool,
) -> Option<(String, i32)> {
    match prog {
        "ls" => Some(cmd_ls(state, args, is_streamed)),
        "cat" => Some(cmd_cat(state, args, stdin, is_streamed)),
        "mkdir" => Some(cmd_mkdir(state, args)),
        "rmdir" => Some(cmd_rmdir(state, args)),
        "touch" => Some(cmd_touch(state, args)),
        "cp" => Some(cmd_cp(state, args)),
        "mv" => Some(cmd_mv(state, args)),
        "rm" => Some(cmd_rm(state, args)),
        "stat" => Some(cmd_stat(state, args)),
        "du" => Some(cmd_du(state, args)),
        "df" => Some(cmd_df(args)),
        "find" => Some(cmd_find(state, args)),
        "basename" => Some(cmd_basename(args)),
        "dirname" => Some(cmd_dirname(args)),
        "realpath" => Some(cmd_realpath(state, args)),
        "tee" => Some(cmd_tee(state, args, stdin)),
        _ => None,
    }
}

fn format_human_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB {
        let whole = bytes / GIB;
        let tenths = ((bytes % GIB) * 10) / GIB;
        format!("{}.{}G", whole, tenths)
    } else if bytes >= MIB {
        let whole = bytes / MIB;
        let tenths = ((bytes % MIB) * 10) / MIB;
        format!("{}.{}M", whole, tenths)
    } else if bytes >= KIB {
        let whole = bytes / KIB;
        let tenths = ((bytes % KIB) * 10) / KIB;
        format!("{}.{}K", whole, tenths)
    } else {
        format!("{}B", bytes)
    }
}

fn path_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/";
    }
    match trimmed.rfind('/') {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    }
}

fn cmd_ls(state: &ArmShellState, args: &[String], is_streamed: bool) -> (String, i32) {
    let mut flag_l = false;
    let mut flag_a = false;
    let mut flag_h = false;
    let mut flag_1 = false;
    let mut paths: Vec<&str> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a[1..].bytes() {
                match b {
                    b'l' => flag_l = true,
                    b'a' => flag_a = true,
                    b'h' => flag_h = true,
                    b'1' => flag_1 = true,
                    _ => {}
                }
            }
        } else {
            paths.push(a.as_str());
        }
    }

    let no_flags = !flag_l && !flag_a && !flag_h && !flag_1;

    // Preserve exact unpiped `[wmos-arm64] ls <dir> entries=<n>` contract when bare `ls` is used.
    if !is_streamed && no_flags && paths.len() <= 1 {
        let display_dir = paths.first().copied().unwrap_or(state.cwd.as_str());
        let resolved = state.resolve(display_dir);
        if let Some(st) = vfs::stat(&resolved) {
            if !st.is_dir {
                return (format!("  {} ({} B)\n", display_dir, st.size), 0);
            }
        } else {
            return (format!("ls: {}: No such file or directory\n", display_dir), 1);
        }
        let entries = vfs::list_dir(&resolved);
        let mut out = format!("[wmos-arm64] ls {} entries={}\n", display_dir, entries.len());
        for (name, sz, is_dir) in entries {
            if is_dir {
                let _ = writeln!(out, "  {}/", name);
            } else {
                let _ = writeln!(out, "  {} ({} B)", name, sz);
            }
        }
        return (out, 0);
    }

    if paths.is_empty() {
        paths.push(".");
    }

    let mut out = String::new();
    let mut code = 0i32;
    let multi = paths.len() > 1;

    for (pidx, raw) in paths.iter().enumerate() {
        let abs = state.resolve(raw);
        let st = match vfs::stat(&abs) {
            Some(s) => s,
            None => {
                let _ = writeln!(out, "ls: {}: No such file or directory", raw);
                code = 1;
                continue;
            }
        };
        if !st.is_dir {
            if flag_l {
                let sz_s = if flag_h {
                    format_human_bytes(st.size as u64)
                } else {
                    format!("{}", st.size)
                };
                let mode = if st.is_proc { "-r--r--r--" } else { "-rw-r--r--" };
                let _ = writeln!(out, "{} 1 wmos wmos {:>6} {}", mode, sz_s, raw);
            } else {
                let _ = writeln!(out, "{}", raw);
            }
            continue;
        }

        if multi {
            if pidx > 0 {
                out.push('\n');
            }
            let _ = writeln!(out, "{}:", raw);
        }

        let mut rows: Vec<(String, usize, bool)> = Vec::new();
        if flag_a {
            rows.push((String::from("."), 0, true));
            rows.push((String::from(".."), 0, true));
        }
        for (name, sz, is_d) in vfs::list_dir(&abs) {
            if !flag_a && name.starts_with('.') {
                continue;
            }
            rows.push((name, sz, is_d));
        }

        for (name, sz, is_d) in rows {
            if flag_l {
                let mode = if is_d {
                    "drwxr-xr-x"
                } else if abs == "/proc" {
                    "-r--r--r--"
                } else {
                    "-rw-r--r--"
                };
                let sz_s = if flag_h {
                    format_human_bytes(sz as u64)
                } else {
                    format!("{}", sz)
                };
                let _ = writeln!(out, "{} 1 wmos wmos {:>6} {}", mode, sz_s, name);
            } else {
                let _ = writeln!(out, "{}", name);
            }
        }
    }

    (out, code)
}

fn cmd_cat(
    state: &ArmShellState,
    args: &[String],
    stdin: Option<&str>,
    is_streamed: bool,
) -> (String, i32) {
    let mut flag_n = false;
    let mut files: Vec<&str> = Vec::new();
    for a in args {
        if a == "-n" {
            flag_n = true;
        } else {
            files.push(a.as_str());
        }
    }

    // Preserve exact unpiped `[wmos-arm64] cat <path> ok bytes=<n>` contract for verify-qemu.sh.
    if !is_streamed && !flag_n && files.len() == 1 && files[0] != "-" {
        let raw = files[0];
        let abs = state.resolve(raw);
        if let Some(bytes) = vfs::read(&abs) {
            let mut out = String::new();
            if let Ok(text) = core::str::from_utf8(&bytes) {
                out.push_str(text);
                if !text.ends_with('\n') {
                    out.push('\n');
                }
            }
            let _ = writeln!(out, "[wmos-arm64] cat {} ok bytes={}", raw, bytes.len());
            return (out, 0);
        } else {
            return (format!("[wmos-arm64] cat {} err=ENOENT\n", raw), 1);
        }
    }

    let mut raw_text = String::new();
    let mut code = 0i32;

    if files.is_empty() {
        if let Some(s) = stdin {
            raw_text.push_str(s);
        }
    } else {
        for f in files {
            if f == "-" {
                if let Some(s) = stdin {
                    raw_text.push_str(s);
                }
            } else {
                let abs = state.resolve(f);
                match vfs::read(&abs) {
                    Some(bytes) => raw_text.push_str(&String::from_utf8_lossy(&bytes)),
                    None => {
                        let _ = writeln!(raw_text, "cat: {}: No such file or directory", f);
                        code = 1;
                    }
                }
            }
        }
    }

    if !flag_n {
        return (raw_text, code);
    }

    let mut numbered = String::new();
    for (idx, line) in raw_text.lines().enumerate() {
        let _ = writeln!(numbered, "{:6}\t{}", idx + 1, line);
    }
    (numbered, code)
}

fn cmd_mkdir(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let mut parents = false;
    let mut dirs: Vec<&str> = Vec::new();
    for a in args {
        if a == "-p" {
            parents = true;
        } else {
            dirs.push(a.as_str());
        }
    }
    if dirs.is_empty() {
        return (String::from("mkdir: missing operand\n"), 1);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for d in dirs {
        let abs = state.resolve(d);
        let res = if parents {
            vfs::mkdir_p(&abs)
        } else {
            vfs::mkdir(&abs)
        };
        if let Err(err) = res {
            let _ = writeln!(out, "mkdir: {}: {}", d, err);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_rmdir(state: &ArmShellState, args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return (String::from("rmdir: missing operand\n"), 1);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for d in args {
        let abs = state.resolve(d);
        if !vfs::is_dir(&abs) {
            let _ = writeln!(out, "rmdir: {}: not a directory", d);
            code = 1;
            continue;
        }
        if let Err(err) = vfs::remove(&abs) {
            let _ = writeln!(out, "rmdir: {}: {}", d, err);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_touch(state: &ArmShellState, args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return (String::from("touch: missing file operand\n"), 1);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for f in args {
        let abs = state.resolve(f);
        if vfs::exists(&abs) {
            continue;
        }
        if let Err(err) = vfs::write(&abs, b"") {
            let _ = writeln!(out, "touch: {}: {}", f, err);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_cp(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let mut recursive = false;
    let mut operands: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a[1..].bytes() {
                if matches!(b, b'r' | b'R' | b'a') {
                    recursive = true;
                }
            }
        } else {
            operands.push(a.as_str());
        }
    }
    if operands.len() < 2 {
        return (String::from("cp: missing file operand\n"), 1);
    }
    let dst_raw = operands[operands.len() - 1];
    let dst_abs = state.resolve(dst_raw);
    let dst_is_dir = vfs::is_dir(&dst_abs);
    let srcs = &operands[..operands.len() - 1];
    if srcs.len() > 1 && !dst_is_dir {
        return (format!("cp: target '{}' is not a directory\n", dst_raw), 1);
    }

    let mut out = String::new();
    let mut code = 0i32;
    for src_raw in srcs {
        let src_abs = state.resolve(src_raw);
        let target = if dst_is_dir {
            format!(
                "{}/{}",
                dst_abs.trim_end_matches('/'),
                path_basename(&src_abs)
            )
        } else {
            dst_abs.clone()
        };
        let res = if recursive {
            vfs::copy_recursive(&src_abs, &target)
        } else {
            vfs::copy_file(&src_abs, &target)
        };
        if let Err(err) = res {
            let _ = writeln!(out, "cp: {}: {}", src_raw, err);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_mv(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let operands: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-') || a.as_str() == "-")
        .map(|s| s.as_str())
        .collect();
    if operands.len() < 2 {
        return (String::from("mv: missing file operand\n"), 1);
    }
    let dst_raw = operands[operands.len() - 1];
    let dst_abs = state.resolve(dst_raw);
    let dst_is_dir = vfs::is_dir(&dst_abs);
    let srcs = &operands[..operands.len() - 1];
    if srcs.len() > 1 && !dst_is_dir {
        return (format!("mv: target '{}' is not a directory\n", dst_raw), 1);
    }

    let mut out = String::new();
    let mut code = 0i32;
    for src_raw in srcs {
        let src_abs = state.resolve(src_raw);
        let target = if dst_is_dir {
            format!(
                "{}/{}",
                dst_abs.trim_end_matches('/'),
                path_basename(&src_abs)
            )
        } else {
            dst_abs.clone()
        };
        if let Err(err) = vfs::rename(&src_abs, &target) {
            let _ = writeln!(out, "mv: {}: {}", src_raw, err);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_rm(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let mut recursive = false;
    let mut force = false;
    let mut targets: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a[1..].bytes() {
                match b {
                    b'r' | b'R' => recursive = true,
                    b'f' => force = true,
                    _ => {}
                }
            }
        } else {
            targets.push(a.as_str());
        }
    }
    if targets.is_empty() {
        if force {
            return (String::new(), 0);
        }
        return (String::from("rm: missing operand\n"), 1);
    }

    let mut out = String::new();
    let mut code = 0i32;
    for t in targets {
        let abs = state.resolve(t);
        let st = match vfs::stat(&abs) {
            Some(s) => s,
            None => {
                if !force {
                    let _ = writeln!(out, "rm: {}: No such file or directory", t);
                    code = 1;
                }
                continue;
            }
        };
        if st.is_dir && !recursive {
            let _ = writeln!(out, "rm: {}: is a directory", t);
            code = 1;
            continue;
        }
        let res = if recursive {
            vfs::remove_recursive(&abs).map(|_| ())
        } else {
            vfs::remove(&abs)
        };
        if let Err(err) = res {
            if !force {
                let _ = writeln!(out, "rm: {}: {}", t, err);
                code = 1;
            }
        }
    }
    (out, code)
}

fn cmd_stat(state: &ArmShellState, args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return (String::from("stat: missing operand\n"), 1);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for raw in args {
        let abs = state.resolve(raw);
        match vfs::stat(&abs) {
            Some(st) => {
                let kind = if st.is_dir {
                    "directory"
                } else if st.is_proc {
                    "virtual proc file"
                } else {
                    "regular file"
                };
                let mode = if st.is_dir {
                    "0755/drwxr-xr-x"
                } else if st.is_proc {
                    "0444/-r--r--r--"
                } else {
                    "0644/-rw-r--r--"
                };
                let blocks = (st.size + 511) / 512;
                let _ = writeln!(out, "  File: {}", abs);
                let _ = writeln!(
                    out,
                    "  Size: {}\tBlocks: {}\tType: {}",
                    st.size, blocks, kind
                );
                let _ = writeln!(out, "Access: ({})\tUid: ( 1000/wmos)\tGid: ( 1000/wmos)", mode);
            }
            None => {
                let _ = writeln!(out, "stat: cannot stat '{}': No such file or directory", raw);
                code = 1;
            }
        }
    }
    (out, code)
}

fn cmd_du(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let mut summary = false;
    let mut human = false;
    let mut targets: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a[1..].bytes() {
                match b {
                    b's' => summary = true,
                    b'h' => human = true,
                    _ => {}
                }
            }
        } else {
            targets.push(a.as_str());
        }
    }
    if targets.is_empty() {
        targets.push(".");
    }

    let mut out = String::new();
    let mut code = 0i32;

    for raw in targets {
        let abs = state.resolve(raw);
        if summary {
            match vfs::usage_bytes(&abs) {
                Some((_, bytes)) => {
                    let sz = if human {
                        format_human_bytes(bytes as u64)
                    } else {
                        format!("{}", (bytes + 1023) / 1024)
                    };
                    let _ = writeln!(out, "{}\t{}", sz, raw);
                }
                None => {
                    let _ = writeln!(out, "du: cannot access '{}': No such file or directory", raw);
                    code = 1;
                }
            }
        } else {
            let mut visited: Vec<String> = Vec::new();
            collect_dirs_postorder(&abs, &mut visited, 0);
            if visited.is_empty() {
                if let Some((_, bytes)) = vfs::usage_bytes(&abs) {
                    let sz = if human {
                        format_human_bytes(bytes as u64)
                    } else {
                        format!("{}", (bytes + 1023) / 1024)
                    };
                    let _ = writeln!(out, "{}\t{}", sz, raw);
                } else {
                    let _ = writeln!(out, "du: cannot access '{}': No such file or directory", raw);
                    code = 1;
                }
            } else {
                for dir in visited {
                    if let Some((_, bytes)) = vfs::usage_bytes(&dir) {
                        let sz = if human {
                            format_human_bytes(bytes as u64)
                        } else {
                            format!("{}", (bytes + 1023) / 1024)
                        };
                        let _ = writeln!(out, "{}\t{}", sz, dir);
                    }
                }
            }
        }
    }
    (out, code)
}

fn collect_dirs_postorder(path: &str, out: &mut Vec<String>, depth: usize) {
    if depth > MAX_FIND_DEPTH || !vfs::is_dir(path) {
        return;
    }
    for (name, _, is_d) in vfs::list_dir(path) {
        if is_d {
            let child = if path == "/" {
                format!("/{}", name)
            } else {
                format!("{}/{}", path, name)
            };
            collect_dirs_postorder(&child, out, depth + 1);
        }
    }
    out.push(String::from(path));
}

fn cmd_df(args: &[String]) -> (String, i32) {
    let human = args.iter().any(|a| a == "-h");
    let hst = alloc_heap::stats();
    let (_, vfs_bytes) = vfs::usage_bytes("/").unwrap_or((0, 0));
    let total = hst.total_bytes as u64;
    let used = (vfs_bytes as u64).min(total);
    let avail = hst.free_bytes as u64;
    let pct = if total > 0 { (used * 100) / total } else { 0 };

    let mut out = String::new();
    if human {
        let _ = writeln!(out, "Filesystem      Size  Used Avail Use% Mounted on");
        let _ = writeln!(
            out,
            "ramfs          {:>5} {:>5} {:>5} {:>3}% /",
            format_human_bytes(total),
            format_human_bytes(used),
            format_human_bytes(avail),
            pct
        );
        let _ = writeln!(out, "procfs            0B    0B    0B   0% /proc");
        if let Some(blk) = virtio_blk::info() {
            let blk_bytes = blk.sectors.saturating_mul(512);
            let _ = writeln!(
                out,
                "/dev/vda       {:>5}    0B {:>5}   0% /dev/disk0",
                format_human_bytes(blk_bytes),
                format_human_bytes(blk_bytes)
            );
        }
    } else {
        let _ = writeln!(out, "Filesystem     1K-blocks  Used Available Use% Mounted on");
        let _ = writeln!(
            out,
            "ramfs          {:>9} {:>5} {:>9} {:>3}% /",
            total / 1024,
            (used + 1023) / 1024,
            avail / 1024,
            pct
        );
        let _ = writeln!(out, "procfs                 0     0         0   0% /proc");
        if let Some(blk) = virtio_blk::info() {
            let blk_kib = blk.sectors / 2;
            let _ = writeln!(
                out,
                "/dev/vda       {:>9}     0 {:>9}   0% /dev/disk0",
                blk_kib, blk_kib
            );
        }
    }
    (out, 0)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn cmd_find(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let mut root_raw = ".";
    let mut idx = 0usize;
    if let Some(first) = args.first() {
        if !first.starts_with('-') {
            root_raw = first.as_str();
            idx = 1;
        }
    }
    let mut name_pat: Option<&str> = None;
    let mut type_filter: Option<char> = None;
    let mut max_depth: usize = MAX_FIND_DEPTH;

    while idx < args.len() {
        match args[idx].as_str() {
            "-name" => {
                if let Some(pat) = args.get(idx + 1) {
                    name_pat = Some(pat.as_str());
                    idx += 2;
                } else {
                    return (String::from("find: missing argument to '-name'\n"), 1);
                }
            }
            "-type" => {
                if let Some(t) = args.get(idx + 1) {
                    type_filter = t.chars().next();
                    idx += 2;
                } else {
                    return (String::from("find: missing argument to '-type'\n"), 1);
                }
            }
            "-maxdepth" => {
                if let Some(d) = args.get(idx + 1) {
                    max_depth = d.parse::<usize>().unwrap_or(MAX_FIND_DEPTH).min(MAX_FIND_DEPTH);
                    idx += 2;
                } else {
                    return (String::from("find: missing argument to '-maxdepth'\n"), 1);
                }
            }
            _ => idx += 1,
        }
    }

    let root_abs = state.resolve(root_raw);
    if !vfs::exists(&root_abs) {
        return (format!("find: '{}': No such file or directory\n", root_raw), 1);
    }

    let mut out = String::new();
    find_walk(&root_abs, name_pat, type_filter, 0, max_depth, &mut out);
    (out, 0)
}

fn find_walk(
    path: &str,
    name_pat: Option<&str>,
    type_filter: Option<char>,
    depth: usize,
    max_depth: usize,
    out: &mut String,
) {
    let st = match vfs::stat(path) {
        Some(s) => s,
        None => return,
    };
    let type_ok = match type_filter {
        Some('d') => st.is_dir,
        Some('f') => !st.is_dir,
        _ => true,
    };
    let name_ok = match name_pat {
        Some(pat) => glob_match(pat, path_basename(path)),
        None => true,
    };
    if type_ok && name_ok {
        let _ = writeln!(out, "{}", path);
    }
    if st.is_dir && depth < max_depth {
        for (name, _, _) in vfs::list_dir(path) {
            let child = if path == "/" {
                format!("/{}", name)
            } else {
                format!("{}/{}", path, name)
            };
            find_walk(&child, name_pat, type_filter, depth + 1, max_depth, out);
        }
    }
}

fn cmd_basename(args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return (String::from("basename: missing operand\n"), 1);
    }
    let base = path_basename(&args[0]);
    let trimmed = if let Some(suf) = args.get(1) {
        if base.len() > suf.len() {
            base.strip_suffix(suf.as_str()).unwrap_or(base)
        } else {
            base
        }
    } else {
        base
    };
    (format!("{}\n", trimmed), 0)
}

fn cmd_dirname(args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return (String::from("dirname: missing operand\n"), 1);
    }
    let trimmed = args[0].trim_end_matches('/');
    if trimmed.is_empty() {
        return (String::from("/\n"), 0);
    }
    let dir = match trimmed.rfind('/') {
        Some(0) => "/",
        Some(idx) => &trimmed[..idx],
        None => ".",
    };
    (format!("{}\n", dir), 0)
}

fn cmd_realpath(state: &ArmShellState, args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return (String::from("realpath: missing operand\n"), 1);
    }
    let mut out = String::new();
    for a in args {
        let _ = writeln!(out, "{}", state.resolve(a));
    }
    (out, 0)
}

fn cmd_tee(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut append = false;
    let mut files: Vec<&str> = Vec::new();
    for a in args {
        if a == "-a" {
            append = true;
        } else {
            files.push(a.as_str());
        }
    }
    let data = stdin.unwrap_or("");
    let mut code = 0i32;
    let mut err_out = String::new();
    for f in files {
        let abs = state.resolve(f);
        if abs == "/dev/null" {
            continue;
        }
        let res = if append {
            vfs::append(&abs, data.as_bytes())
        } else {
            vfs::write(&abs, data.as_bytes())
        };
        if let Err(err) = res {
            let _ = writeln!(err_out, "tee: {}: {}", f, err);
            code = 1;
        }
    }
    let mut out = String::from(data);
    out.push_str(&err_out);
    (out, code)
}

// ---------------------------------------------------------------------------
// 6. Text Processing, Base64, SHA-256, Pure-Rust RFC 1321 MD5, Seq & Expr
// ---------------------------------------------------------------------------

fn dispatch_text_hash(
    state: &ArmShellState,
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Option<(String, i32)> {
    match prog {
        "head" => Some(cmd_head(state, args, stdin)),
        "tail" => Some(cmd_tail(state, args, stdin)),
        "wc" => Some(cmd_wc(state, args, stdin)),
        "grep" => Some(cmd_grep(state, args, stdin)),
        "sort" => Some(cmd_sort(state, args, stdin)),
        "uniq" => Some(cmd_uniq(state, args, stdin)),
        "tr" => Some(cmd_tr(args, stdin)),
        "cut" => Some(cmd_cut(state, args, stdin)),
        "sed" => Some(cmd_sed(state, args, stdin)),
        "base64" => Some(cmd_base64(state, args, stdin)),
        "shasum" => Some(cmd_shasum(state, args, stdin)),
        "sha256sum" => Some(cmd_sha256sum(state, args, stdin)),
        "md5sum" => Some(cmd_md5sum(state, args, stdin)),
        "md5" => Some(cmd_md5_macos(state, args, stdin)),
        "seq" => Some(cmd_seq(args)),
        "expr" => Some(cmd_expr(args)),
        _ => None,
    }
}

fn read_input_text(
    state: &ArmShellState,
    files: &[&str],
    stdin: Option<&str>,
) -> Result<String, String> {
    if files.is_empty() {
        return Ok(String::from(stdin.unwrap_or("")));
    }
    let mut acc = String::new();
    for &f in files {
        if f == "-" {
            acc.push_str(stdin.unwrap_or(""));
        } else {
            let abs = state.resolve(f);
            match vfs::read(&abs) {
                Some(b) => acc.push_str(&String::from_utf8_lossy(&b)),
                None => return Err(format!("{}: No such file or directory\n", f)),
            }
        }
    }
    Ok(acc)
}

fn read_input_bytes(
    state: &ArmShellState,
    file: Option<&str>,
    stdin: Option<&str>,
) -> Result<Vec<u8>, String> {
    match file {
        None | Some("-") => Ok(stdin.unwrap_or("").as_bytes().to_vec()),
        Some(f) => {
            let abs = state.resolve(f);
            vfs::read(&abs).ok_or_else(|| format!("{}: No such file or directory\n", f))
        }
    }
}

fn cmd_head(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut n = 10usize;
    let mut files: Vec<&str> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-n" {
            if let Some(num) = args.get(i + 1) {
                n = num.parse::<usize>().unwrap_or(10);
                i += 2;
                continue;
            }
        } else if let Some(rest) = a.strip_prefix("-n") {
            if !rest.is_empty() {
                n = rest.parse::<usize>().unwrap_or(10);
                i += 1;
                continue;
            }
        } else if let Some(rest) = a.strip_prefix('-') {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                n = rest.parse::<usize>().unwrap_or(10);
                i += 1;
                continue;
            }
        }
        files.push(a);
        i += 1;
    }

    let text = match read_input_text(state, &files, stdin) {
        Ok(t) => t,
        Err(e) => return (format!("head: {}", e), 1),
    };
    let mut out = String::new();
    for line in text.lines().take(n) {
        let _ = writeln!(out, "{}", line);
    }
    (out, 0)
}

fn cmd_tail(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut n = 10usize;
    let mut files: Vec<&str> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-n" {
            if let Some(num) = args.get(i + 1) {
                n = num.parse::<usize>().unwrap_or(10);
                i += 2;
                continue;
            }
        } else if let Some(rest) = a.strip_prefix("-n") {
            if !rest.is_empty() {
                n = rest.parse::<usize>().unwrap_or(10);
                i += 1;
                continue;
            }
        } else if let Some(rest) = a.strip_prefix('-') {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                n = rest.parse::<usize>().unwrap_or(10);
                i += 1;
                continue;
            }
        }
        files.push(a);
        i += 1;
    }

    let text = match read_input_text(state, &files, stdin) {
        Ok(t) => t,
        Err(e) => return (format!("tail: {}", e), 1),
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    let mut out = String::new();
    for line in &lines[start..] {
        let _ = writeln!(out, "{}", line);
    }
    (out, 0)
}

fn cmd_wc(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut flag_l = false;
    let mut flag_w = false;
    let mut flag_c = false;
    let mut files: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a[1..].bytes() {
                match b {
                    b'l' => flag_l = true,
                    b'w' => flag_w = true,
                    b'c' => flag_c = true,
                    _ => {}
                }
            }
        } else {
            files.push(a.as_str());
        }
    }
    if !flag_l && !flag_w && !flag_c {
        flag_l = true;
        flag_w = true;
        flag_c = true;
    }

    let text = match read_input_text(state, &files, stdin) {
        Ok(t) => t,
        Err(e) => return (format!("wc: {}", e), 1),
    };
    let lines = text.bytes().filter(|&b| b == b'\n').count();
    let words = text.split_ascii_whitespace().count();
    let bytes = text.len();

    let mut cols: Vec<String> = Vec::new();
    if flag_l {
        cols.push(format!("{}", lines));
    }
    if flag_w {
        cols.push(format!("{}", words));
    }
    if flag_c {
        cols.push(format!("{}", bytes));
    }
    let mut out = cols.join(" ");
    if files.len() == 1 && files[0] != "-" {
        out.push(' ');
        out.push_str(files[0]);
    }
    out.push('\n');
    (out, 0)
}

fn grep_line_matches(line: &str, pattern: &str, ignore_case: bool) -> bool {
    let line_cmp: String;
    let pat_cmp: String;
    let (h, p) = if ignore_case {
        line_cmp = line.to_ascii_lowercase();
        pat_cmp = pattern.to_ascii_lowercase();
        (line_cmp.as_str(), pat_cmp.as_str())
    } else {
        (line, pattern)
    };

    for alt in p.split('|') {
        let anchored_start = alt.starts_with('^');
        let anchored_end = alt.ends_with('$');
        let core = alt
            .strip_prefix('^')
            .unwrap_or(alt)
            .strip_suffix('$')
            .unwrap_or(alt.strip_prefix('^').unwrap_or(alt));
        let matched = match (anchored_start, anchored_end) {
            (true, true) => h == core,
            (true, false) => h.starts_with(core),
            (false, true) => h.ends_with(core),
            (false, false) => h.contains(core),
        };
        if matched {
            return true;
        }
    }
    false
}

fn cmd_grep(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut flag_i = false;
    let mut flag_v = false;
    let mut flag_n = false;
    let mut flag_c = false;
    let mut flag_q = false;
    let mut pos: Vec<&str> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 && pos.is_empty() {
            for b in a[1..].bytes() {
                match b {
                    b'i' => flag_i = true,
                    b'v' => flag_v = true,
                    b'n' => flag_n = true,
                    b'c' => flag_c = true,
                    b'q' => flag_q = true,
                    b'E' | b'F' => {}
                    _ => {}
                }
            }
        } else {
            pos.push(a.as_str());
        }
    }

    if pos.is_empty() {
        return (String::from("grep: missing pattern\n"), 2);
    }
    let pattern = pos[0];
    let files = &pos[1..];
    let text = match read_input_text(state, files, stdin) {
        Ok(t) => t,
        Err(e) => return (format!("grep: {}", e), 2),
    };

    let mut out = String::new();
    let mut count = 0usize;
    for (idx, line) in text.lines().enumerate() {
        let mut hit = grep_line_matches(line, pattern, flag_i);
        if flag_v {
            hit = !hit;
        }
        if hit {
            count += 1;
            if !flag_c && !flag_q {
                if flag_n {
                    let _ = writeln!(out, "{}:{}", idx + 1, line);
                } else {
                    let _ = writeln!(out, "{}", line);
                }
            }
        }
    }
    if flag_c && !flag_q {
        let _ = writeln!(out, "{}", count);
    }
    (out, if count > 0 { 0 } else { 1 })
}

fn parse_leading_int(s: &str) -> i64 {
    let t = s.trim_start();
    let bytes = t.as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    let mut end = 0usize;
    if bytes[0] == b'-' || bytes[0] == b'+' {
        end = 1;
    }
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    t[..end].parse::<i64>().unwrap_or(0)
}

fn cmd_sort(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut reverse = false;
    let mut numeric = false;
    let mut unique = false;
    let mut fold_case = false;
    let mut files: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a[1..].bytes() {
                match b {
                    b'r' => reverse = true,
                    b'n' => numeric = true,
                    b'u' => unique = true,
                    b'f' => fold_case = true,
                    _ => {}
                }
            }
        } else {
            files.push(a.as_str());
        }
    }

    let text = match read_input_text(state, &files, stdin) {
        Ok(t) => t,
        Err(e) => return (format!("sort: {}", e), 1),
    };
    let mut lines: Vec<&str> = text.lines().collect();
    lines.sort_by(|a, b| {
        let ord = if numeric {
            parse_leading_int(a)
                .cmp(&parse_leading_int(b))
                .then_with(|| a.cmp(b))
        } else if fold_case {
            a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())
        } else {
            a.cmp(b)
        };
        if reverse { ord.reverse() } else { ord }
    });
    if unique {
        lines.dedup_by(|a, b| {
            if numeric {
                parse_leading_int(a) == parse_leading_int(b) && *a == *b
            } else if fold_case {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        });
    }
    let mut out = String::new();
    for l in lines {
        let _ = writeln!(out, "{}", l);
    }
    (out, 0)
}

fn cmd_uniq(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut flag_c = false;
    let mut flag_d = false;
    let mut flag_u = false;
    let mut files: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a[1..].bytes() {
                match b {
                    b'c' => flag_c = true,
                    b'd' => flag_d = true,
                    b'u' => flag_u = true,
                    _ => {}
                }
            }
        } else {
            files.push(a.as_str());
        }
    }
    let text = match read_input_text(state, &files, stdin) {
        Ok(t) => t,
        Err(e) => return (format!("uniq: {}", e), 1),
    };

    let mut groups: Vec<(&str, usize)> = Vec::new();
    for line in text.lines() {
        if let Some(last) = groups.last_mut() {
            if last.0 == line {
                last.1 += 1;
                continue;
            }
        }
        groups.push((line, 1));
    }

    let mut out = String::new();
    for (line, cnt) in groups {
        if flag_d && cnt < 2 {
            continue;
        }
        if flag_u && cnt != 1 {
            continue;
        }
        if flag_c {
            let _ = writeln!(out, "{:7} {}", cnt, line);
        } else {
            let _ = writeln!(out, "{}", line);
        }
    }
    (out, 0)
}

fn expand_tr_set(spec: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let bytes = spec.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"[:lower:]") {
            out.extend(b'a'..=b'z');
            i += 9;
            continue;
        }
        if bytes[i..].starts_with(b"[:upper:]") {
            out.extend(b'A'..=b'Z');
            i += 9;
            continue;
        }
        if bytes[i..].starts_with(b"[:digit:]") {
            out.extend(b'0'..=b'9');
            i += 9;
            continue;
        }
        if bytes[i..].starts_with(b"[:space:]") {
            out.extend_from_slice(b" \t\n\r");
            i += 9;
            continue;
        }
        let ch = if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let c = match bytes[i + 1] {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                b'\\' => b'\\',
                other => other,
            };
            i += 2;
            c
        } else {
            let c = bytes[i];
            i += 1;
            c
        };
        if i + 1 < bytes.len() && bytes[i] == b'-' {
            let end = bytes[i + 1];
            if ch <= end {
                for b in ch..=end {
                    out.push(b);
                }
                i += 2;
                continue;
            }
        }
        out.push(ch);
    }
    out
}

fn cmd_tr(args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut delete = false;
    let mut squeeze = false;
    let mut sets: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 && sets.is_empty() {
            for b in a[1..].bytes() {
                match b {
                    b'd' => delete = true,
                    b's' => squeeze = true,
                    _ => {}
                }
            }
        } else {
            sets.push(a.as_str());
        }
    }
    if sets.is_empty() {
        return (String::from("tr: missing operand\n"), 1);
    }
    let set1 = expand_tr_set(sets[0]);
    let set2 = sets.get(1).map(|s| expand_tr_set(s)).unwrap_or_default();
    let input = stdin.unwrap_or("");
    let mut out_bytes: Vec<u8> = Vec::with_capacity(input.len());

    if delete {
        for &b in input.as_bytes() {
            if !set1.contains(&b) {
                out_bytes.push(b);
            }
        }
    } else if !set2.is_empty() {
        let last2 = *set2.last().unwrap_or(&b' ');
        for &b in input.as_bytes() {
            let mapped = if let Some(pos) = set1.iter().position(|&c| c == b) {
                set2.get(pos).copied().unwrap_or(last2)
            } else {
                b
            };
            if squeeze && set2.contains(&mapped) && out_bytes.last() == Some(&mapped) {
                continue;
            }
            out_bytes.push(mapped);
        }
    } else if squeeze {
        for &b in input.as_bytes() {
            if set1.contains(&b) && out_bytes.last() == Some(&b) {
                continue;
            }
            out_bytes.push(b);
        }
    } else {
        return (String::from("tr: missing second operand\n"), 1);
    }

    (String::from_utf8_lossy(&out_bytes).into_owned(), 0)
}

fn parse_cut_ranges(spec: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        if let Some(dash) = part.find('-') {
            let a = &part[..dash];
            let b = &part[dash + 1..];
            let start = if a.is_empty() {
                1
            } else {
                a.parse::<usize>().unwrap_or(1).max(1)
            };
            let end = if b.is_empty() {
                usize::MAX
            } else {
                b.parse::<usize>().unwrap_or(start)
            };
            if start <= end {
                ranges.push((start, end));
            }
        } else if let Ok(n) = part.parse::<usize>() {
            if n >= 1 {
                ranges.push((n, n));
            }
        }
    }
    ranges
}

fn in_cut_ranges(idx_1based: usize, ranges: &[(usize, usize)]) -> bool {
    ranges
        .iter()
        .any(|&(s, e)| idx_1based >= s && idx_1based <= e)
}

fn cmd_cut(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut delim = '\t';
    let mut field_spec: Option<&str> = None;
    let mut char_spec: Option<&str> = None;
    let mut files: Vec<&str> = Vec::new();
    let mut i = 0usize;

    while i < args.len() {
        let a = args[i].as_str();
        if a == "-d" {
            if let Some(d) = args.get(i + 1) {
                delim = d.chars().next().unwrap_or('\t');
                i += 2;
                continue;
            }
        } else if let Some(d) = a.strip_prefix("-d") {
            if !d.is_empty() {
                delim = d.chars().next().unwrap_or('\t');
                i += 1;
                continue;
            }
        } else if a == "-f" {
            if let Some(f) = args.get(i + 1) {
                field_spec = Some(f.as_str());
                i += 2;
                continue;
            }
        } else if let Some(f) = a.strip_prefix("-f") {
            if !f.is_empty() {
                field_spec = Some(f);
                i += 1;
                continue;
            }
        } else if a == "-c" {
            if let Some(c) = args.get(i + 1) {
                char_spec = Some(c.as_str());
                i += 2;
                continue;
            }
        } else if let Some(c) = a.strip_prefix("-c") {
            if !c.is_empty() {
                char_spec = Some(c);
                i += 1;
                continue;
            }
        }
        files.push(a);
        i += 1;
    }

    let text = match read_input_text(state, &files, stdin) {
        Ok(t) => t,
        Err(e) => return (format!("cut: {}", e), 1),
    };
    let mut out = String::new();

    if let Some(spec) = field_spec {
        let ranges = parse_cut_ranges(spec);
        for line in text.lines() {
            if !line.contains(delim) {
                let _ = writeln!(out, "{}", line);
                continue;
            }
            let picked: Vec<&str> = line
                .split(delim)
                .enumerate()
                .filter(|(idx, _)| in_cut_ranges(idx + 1, &ranges))
                .map(|(_, f)| f)
                .collect();
            let mut sep = String::new();
            sep.push(delim);
            let _ = writeln!(out, "{}", picked.join(&sep));
        }
    } else if let Some(spec) = char_spec {
        let ranges = parse_cut_ranges(spec);
        for line in text.lines() {
            for (idx, ch) in line.chars().enumerate() {
                if in_cut_ranges(idx + 1, &ranges) {
                    out.push(ch);
                }
            }
            out.push('\n');
        }
    } else {
        return (String::from("cut: must specify -f or -c\n"), 1);
    }

    (out, 0)
}

fn sed_substitute(
    line: &str,
    pat: &str,
    repl: &str,
    global: bool,
    ignore_case: bool,
) -> (String, bool) {
    if pat.is_empty() {
        return (String::from(line), false);
    }
    let hay = if ignore_case {
        line.to_ascii_lowercase()
    } else {
        String::from(line)
    };
    let needle = if ignore_case {
        pat.to_ascii_lowercase()
    } else {
        String::from(pat)
    };

    let mut out = String::new();
    let mut pos = 0usize;
    let mut changed = false;

    while pos <= line.len() {
        if let Some(rel) = hay[pos..].find(&needle) {
            let start = pos + rel;
            let end = start + needle.len();
            out.push_str(&line[pos..start]);
            let matched = &line[start..end];
            for ch in repl.chars() {
                if ch == '&' {
                    out.push_str(matched);
                } else {
                    out.push(ch);
                }
            }
            changed = true;
            pos = end;
            if !global {
                out.push_str(&line[pos..]);
                break;
            }
        } else {
            out.push_str(&line[pos..]);
            break;
        }
    }
    (out, changed)
}

fn cmd_sed(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut suppress = false;
    let mut scripts: Vec<&str> = Vec::new();
    let mut files: Vec<&str> = Vec::new();
    let mut i = 0usize;

    while i < args.len() {
        let a = args[i].as_str();
        if a == "-n" {
            suppress = true;
            i += 1;
        } else if a == "-e" {
            if let Some(sc) = args.get(i + 1) {
                scripts.push(sc.as_str());
                i += 2;
            } else {
                return (String::from("sed: missing script after -e\n"), 1);
            }
        } else if scripts.is_empty() {
            scripts.push(a);
            i += 1;
        } else {
            files.push(a);
            i += 1;
        }
    }

    if scripts.is_empty() {
        return (String::from("sed: missing script\n"), 1);
    }
    let text = match read_input_text(state, &files, stdin) {
        Ok(t) => t,
        Err(e) => return (format!("sed: {}", e), 1),
    };

    let mut out = String::new();
    for (idx, orig_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let mut cur = String::from(orig_line);
        let mut deleted = false;
        let mut explicit_print = false;

        for &script in &scripts {
            for stmt in script.split(';') {
                let s = stmt.trim();
                if s.is_empty() {
                    continue;
                }
                if s.starts_with('s') && s.len() >= 4 {
                    let delim = s.as_bytes()[1] as char;
                    let parts: Vec<&str> = s[2..].split(delim).collect();
                    if parts.len() >= 2 {
                        let pat = parts[0];
                        let repl = parts[1];
                        let flags = parts.get(2).copied().unwrap_or("");
                        let global = flags.contains('g');
                        let icase = flags.contains('i') || flags.contains('I');
                        let print_f = flags.contains('p');
                        let (next, changed) = sed_substitute(&cur, pat, repl, global, icase);
                        cur = next;
                        if changed && print_f {
                            explicit_print = true;
                        }
                    }
                } else if let Some(num_s) = s.strip_suffix('d') {
                    if num_s.starts_with('/') && num_s.ends_with('/') && num_s.len() >= 2 {
                        let pat = &num_s[1..num_s.len() - 1];
                        if cur.contains(pat) {
                            deleted = true;
                            break;
                        }
                    } else if let Ok(n) = num_s.parse::<usize>() {
                        if line_no == n {
                            deleted = true;
                            break;
                        }
                    }
                } else if let Some(addr) = s.strip_suffix('p') {
                    if let Some(comma) = addr.find(',') {
                        let a = addr[..comma].parse::<usize>().unwrap_or(1);
                        let b = addr[comma + 1..].parse::<usize>().unwrap_or(usize::MAX);
                        if line_no >= a && line_no <= b {
                            explicit_print = true;
                        }
                    } else if addr.starts_with('/') && addr.ends_with('/') && addr.len() >= 2 {
                        let pat = &addr[1..addr.len() - 1];
                        if cur.contains(pat) {
                            explicit_print = true;
                        }
                    } else if let Ok(n) = addr.parse::<usize>() {
                        if line_no == n {
                            explicit_print = true;
                        }
                    }
                }
            }
            if deleted {
                break;
            }
        }

        if !deleted {
            if explicit_print {
                let _ = writeln!(out, "{}", cur);
            }
            if !suppress {
                let _ = writeln!(out, "{}", cur);
            }
        }
    }

    (out, 0)
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut i = 0usize;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < input.len() {
            out.push(B64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(B64_TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    let filtered: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if filtered.len() % 4 != 0 {
        return Err("invalid base64 length");
    }
    let mut out = Vec::with_capacity((filtered.len() / 4) * 3);
    let mut i = 0usize;
    while i < filtered.len() {
        let c0 = b64_val(filtered[i]).ok_or("invalid base64 character")? as u32;
        let c1 = b64_val(filtered[i + 1]).ok_or("invalid base64 character")? as u32;
        let pad2 = filtered[i + 2] == b'=';
        let pad3 = filtered[i + 3] == b'=';
        let c2 = if pad2 {
            0
        } else {
            b64_val(filtered[i + 2]).ok_or("invalid base64 character")? as u32
        };
        let c3 = if pad3 {
            0
        } else {
            b64_val(filtered[i + 3]).ok_or("invalid base64 character")? as u32
        };
        let triple = (c0 << 18) | (c1 << 12) | (c2 << 6) | c3;
        out.push(((triple >> 16) & 0xFF) as u8);
        if !pad2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if !pad3 {
            out.push((triple & 0xFF) as u8);
        }
        i += 4;
    }
    Ok(out)
}

fn cmd_base64(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut decode = false;
    let mut file: Option<&str> = None;
    for a in args {
        if a == "-d" || a == "-D" || a == "--decode" {
            decode = true;
        } else if !a.starts_with('-') || a == "-" {
            file = Some(a.as_str());
        }
    }
    let bytes = match read_input_bytes(state, file, stdin) {
        Ok(b) => b,
        Err(e) => return (format!("base64: {}", e), 1),
    };
    if decode {
        match base64_decode(&bytes) {
            Ok(decoded) => (String::from_utf8_lossy(&decoded).into_owned(), 0),
            Err(err) => (format!("base64: {}\n", err), 1),
        }
    } else {
        let mut enc = base64_encode(&bytes);
        enc.push('\n');
        (enc, 0)
    }
}

fn hex_string(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn cmd_sha256sum(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let files: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-') || a.as_str() == "-")
        .map(|s| s.as_str())
        .collect();
    if files.is_empty() {
        let d = sha256::digest(stdin.unwrap_or("").as_bytes());
        return (format!("{}  -\n", hex_string(&d)), 0);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for f in files {
        match read_input_bytes(state, Some(f), stdin) {
            Ok(bytes) => {
                let d = sha256::digest(&bytes);
                let _ = writeln!(out, "{}  {}", hex_string(&d), f);
            }
            Err(e) => {
                let _ = write!(out, "sha256sum: {}", e);
                code = 1;
            }
        }
    }
    (out, code)
}

fn cmd_shasum(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "-a" {
            i += 2;
            continue;
        }
        if args[i].starts_with("-a") {
            i += 1;
            continue;
        }
        files.push(args[i].clone());
        i += 1;
    }
    cmd_sha256sum(state, &files, stdin)
}

/// Pure-Rust `#![no_std]` RFC 1321 MD5 message digest (zero floating-point).
pub fn md5_digest(data: &[u8]) -> [u8; 16] {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
        0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
        0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
        0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
        0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let total_padded = ((data.len() + 9 + 63) / 64) * 64;
    let mut pos = 0usize;

    while pos < total_padded {
        let mut block = [0u8; 64];
        for i in 0..64 {
            let idx = pos + i;
            if idx < data.len() {
                block[i] = data[idx];
            } else if idx == data.len() {
                block[i] = 0x80;
            } else if idx >= total_padded - 8 {
                let shift = (idx - (total_padded - 8)) * 8;
                block[i] = ((bit_len >> shift) & 0xFF) as u8;
            }
        }
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f_sum = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f_sum.rotate_left(S[i]));
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
        pos += 64;
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn cmd_md5sum(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let files: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-') || a.as_str() == "-")
        .map(|s| s.as_str())
        .collect();
    if files.is_empty() {
        let d = md5_digest(stdin.unwrap_or("").as_bytes());
        return (format!("{}  -\n", hex_string(&d)), 0);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for f in files {
        match read_input_bytes(state, Some(f), stdin) {
            Ok(bytes) => {
                let d = md5_digest(&bytes);
                let _ = writeln!(out, "{}  {}", hex_string(&d), f);
            }
            Err(e) => {
                let _ = write!(out, "md5sum: {}", e);
                code = 1;
            }
        }
    }
    (out, code)
}

fn cmd_md5_macos(state: &ArmShellState, args: &[String], stdin: Option<&str>) -> (String, i32) {
    let mut quiet = false;
    let mut literal: Option<&str> = None;
    let mut files: Vec<&str> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-q" => {
                quiet = true;
                i += 1;
            }
            "-s" => {
                if let Some(s) = args.get(i + 1) {
                    literal = Some(s.as_str());
                    i += 2;
                } else {
                    return (String::from("md5: option -s requires an argument\n"), 1);
                }
            }
            other => {
                files.push(other);
                i += 1;
            }
        }
    }

    if let Some(s) = literal {
        let hex = hex_string(&md5_digest(s.as_bytes()));
        if quiet {
            return (format!("{}\n", hex), 0);
        }
        return (format!("MD5 (\"{}\") = {}\n", s, hex), 0);
    }
    if files.is_empty() {
        let hex = hex_string(&md5_digest(stdin.unwrap_or("").as_bytes()));
        return (format!("{}\n", hex), 0);
    }
    let mut out = String::new();
    let mut code = 0i32;
    for f in files {
        match read_input_bytes(state, Some(f), stdin) {
            Ok(bytes) => {
                let hex = hex_string(&md5_digest(&bytes));
                if quiet {
                    let _ = writeln!(out, "{}", hex);
                } else {
                    let _ = writeln!(out, "MD5 ({}) = {}", f, hex);
                }
            }
            Err(e) => {
                let _ = write!(out, "md5: {}", e);
                code = 1;
            }
        }
    }
    (out, code)
}

fn cmd_seq(args: &[String]) -> (String, i32) {
    let mut sep = "\n";
    let mut nums: Vec<i64> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "-s" {
            if let Some(s) = args.get(i + 1) {
                sep = s.as_str();
                i += 2;
                continue;
            }
        }
        if let Some(v) = parse_i64_flexible(&args[i]) {
            nums.push(v);
        } else {
            return (format!("seq: invalid number '{}'\n", args[i]), 1);
        }
        i += 1;
    }

    let (first, step, last) = match nums.as_slice() {
        [l] => (1i64, 1i64, *l),
        [f, l] => (*f, 1i64, *l),
        [f, s, l] => (*f, *s, *l),
        _ => return (String::from("seq: usage: seq [FIRST [INCREMENT]] LAST\n"), 1),
    };
    if step == 0 {
        return (String::from("seq: zero increment\n"), 1);
    }

    let mut out = String::new();
    let mut cur = first;
    let mut count = 0usize;
    while (step > 0 && cur <= last) || (step < 0 && cur >= last) {
        if count > 0 {
            out.push_str(sep);
        }
        let _ = write!(out, "{}", cur);
        count += 1;
        if count >= 4096 {
            break;
        }
        match cur.checked_add(step) {
            Some(next) => cur = next,
            None => break,
        }
    }
    if count > 0 {
        out.push('\n');
    }
    (out, 0)
}

fn cmd_expr(args: &[String]) -> (String, i32) {
    if args.len() == 2 && args[0] == "length" {
        let len = args[1].chars().count();
        return (format!("{}\n", len), if len == 0 { 1 } else { 0 });
    }
    if args.len() == 4 && args[0] == "substr" {
        let pos = args[2].parse::<usize>().unwrap_or(1);
        let len = args[3].parse::<usize>().unwrap_or(0);
        let sub: String = if pos == 0 {
            String::new()
        } else {
            args[1].chars().skip(pos - 1).take(len).collect()
        };
        let code = if sub.is_empty() { 1 } else { 0 };
        return (format!("{}\n", sub), code);
    }
    if args.len() == 3 {
        let a = args[0].as_str();
        let op = args[1].as_str();
        let b = args[2].as_str();
        if let (Some(x), Some(y)) = (parse_i64_flexible(a), parse_i64_flexible(b)) {
            let res = match op {
                "+" => x.wrapping_add(y),
                "-" => x.wrapping_sub(y),
                "*" => x.wrapping_mul(y),
                "/" => {
                    if y == 0 {
                        return (String::from("expr: division by zero\n"), 2);
                    }
                    x.wrapping_div(y)
                }
                "%" => {
                    if y == 0 {
                        return (String::from("expr: division by zero\n"), 2);
                    }
                    x.wrapping_rem(y)
                }
                "=" | "==" => i64::from(x == y),
                "!=" => i64::from(x != y),
                "<" => i64::from(x < y),
                "<=" => i64::from(x <= y),
                ">" => i64::from(x > y),
                ">=" => i64::from(x >= y),
                _ => return (format!("expr: unknown operator '{}'\n", op), 2),
            };
            return (format!("{}\n", res), if res == 0 { 1 } else { 0 });
        }
        let cmp = match op {
            "=" | "==" => i64::from(a == b),
            "!=" => i64::from(a != b),
            "<" => i64::from(a < b),
            "<=" => i64::from(a <= b),
            ">" => i64::from(a > b),
            ">=" => i64::from(a >= b),
            _ => return (String::from("expr: non-integer argument\n"), 2),
        };
        return (format!("{}\n", cmp), if cmp == 0 { 1 } else { 0 });
    }
    if args.len() == 1 {
        let code = if args[0].is_empty() || args[0] == "0" {
            1
        } else {
            0
        };
        return (format!("{}\n", args[0]), code);
    }
    (String::from("expr: syntax error\n"), 2)
}

// ---------------------------------------------------------------------------
// 7. Linux & macOS System & Network Utilities (Live ARM64 Hardware & Drivers)
// ---------------------------------------------------------------------------

fn dispatch_sys_net(
    state: &ArmShellState,
    prog: &str,
    args: &[String],
) -> Option<(String, i32)> {
    match prog {
        "uname" => Some(cmd_uname(args)),
        "whoami" => Some(cmd_whoami(state)),
        "id" => Some(cmd_id(state, args)),
        "hostname" => Some((format!("{}\n", read_hostname()), 0)),
        "arch" => Some((String::from("aarch64\n"), 0)),
        "nproc" => Some((String::from("1\n"), 0)),
        "uptime" => Some(cmd_uptime()),
        "date" => Some(cmd_date(args)),
        "free" => Some(cmd_free(args)),
        "ps" => Some(cmd_ps()),
        "sw_vers" => Some(cmd_sw_vers(args)),
        "sysctl" => Some(cmd_sysctl(args)),
        "vm_stat" => Some(cmd_vm_stat()),
        "diskutil" => Some(cmd_diskutil(args)),
        "ifconfig" => Some(cmd_ifconfig(args)),
        "ip" => Some(cmd_ip(args)),
        _ => None,
    }
}

fn read_hostname() -> String {
    if let Some(bytes) = vfs::read("/etc/hostname") {
        if let Ok(s) = core::str::from_utf8(&bytes) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return String::from(trimmed);
            }
        }
    }
    String::from("wmos-arm64")
}

fn decode_cpu_brand(midr: u64, el: u64) -> String {
    let imp = (midr >> 24) & 0xFF;
    let part = (midr >> 4) & 0xFFF;
    let model = match (imp, part) {
        (0x41, 0xD03) => "ARM Cortex-A53",
        (0x41, 0xD05) => "ARM Cortex-A55",
        (0x41, 0xD07) => "ARM Cortex-A57",
        (0x41, 0xD08) => "ARM Cortex-A72",
        (0x41, 0xD0B) => "ARM Cortex-A76",
        (0x61, _) => "Apple Silicon ARM64",
        _ => "ARMv8-A AArch64 Processor",
    };
    format!("{} (MIDR={:#010x}, EL{})", model, midr, el)
}

fn cmd_uname(args: &[String]) -> (String, i32) {
    let el = crate::current_el();
    // Bare `uname` preserves exact `WMOS aarch64 v76.0.0 ...` marker for scripts/verify-qemu.sh.
    if args.is_empty() {
        return (
            format!(
                "WMOS aarch64 v76.0.0 Native ARM64-EL{} (AVF/pKVM + QEMU virt)\n",
                el
            ),
            0,
        );
    }
    let host = read_hostname();
    let mut s_f = false;
    let mut n_f = false;
    let mut r_f = false;
    let mut v_f = false;
    let mut m_f = false;
    let mut p_f = false;
    let mut o_f = false;

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a[1..].bytes() {
                match b {
                    b'a' => {
                        s_f = true;
                        n_f = true;
                        r_f = true;
                        v_f = true;
                        m_f = true;
                    }
                    b's' => s_f = true,
                    b'n' => n_f = true,
                    b'r' => r_f = true,
                    b'v' => v_f = true,
                    b'm' => m_f = true,
                    b'p' => p_f = true,
                    b'o' => o_f = true,
                    _ => {}
                }
            }
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if s_f {
        parts.push(String::from("WMOS"));
    }
    if n_f {
        parts.push(host);
    }
    if r_f {
        parts.push(String::from("76.0.0-aarch64"));
    }
    if v_f {
        parts.push(format!("WMOS-ARM64-EL{}", el));
    }
    if m_f || p_f {
        parts.push(String::from("aarch64"));
    }
    if o_f {
        parts.push(String::from("WMOS/ARM64"));
    }
    if parts.is_empty() {
        parts.push(String::from("WMOS"));
    }
    (format!("{}\n", parts.join(" ")), 0)
}

fn cmd_whoami(state: &ArmShellState) -> (String, i32) {
    let user = state
        .env
        .get("USER")
        .map(|s| s.as_str())
        .unwrap_or("wmos");
    (format!("{}\n", user), 0)
}

fn cmd_id(state: &ArmShellState, args: &[String]) -> (String, i32) {
    let user = state
        .env
        .get("USER")
        .map(|s| s.as_str())
        .unwrap_or("wmos");
    let flag_u = args.iter().any(|a| a == "-u" || a == "-un" || a == "-nu");
    let flag_g = args.iter().any(|a| a == "-g" || a == "-gn" || a == "-ng");
    let flag_n = args
        .iter()
        .any(|a| a == "-n" || a == "-un" || a == "-nu" || a == "-gn" || a == "-ng");
    if flag_u {
        if flag_n {
            return (format!("{}\n", user), 0);
        }
        return (String::from("1000\n"), 0);
    }
    if flag_g {
        if flag_n {
            return (format!("{}\n", user), 0);
        }
        return (String::from("1000\n"), 0);
    }
    (
        format!(
            "uid=1000({}) gid=1000({}) groups=1000({}),0(wheel)\n",
            user, user, user
        ),
        0,
    )
}

fn cmd_uptime() -> (String, i32) {
    let ms = gic::uptime_ms();
    let total_secs = ms / 1000;
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    let ticks = gic::ticks();
    let irqs = exc::irq_count();
    (
        format!(
            "up {} days, {:02}:{:02}:{:02} ({} ms, ticks={}, irqs={})\n",
            days, hours, mins, secs, ms, ticks, irqs
        ),
        0,
    )
}

fn cmd_date(args: &[String]) -> (String, i32) {
    let up_secs = gic::uptime_ms() / 1000;
    // Monotonic boot-anchored UTC timestamp (2025-01-01T00:00:00Z + uptime seconds).
    const BASE_EPOCH: u64 = 1_735_689_600;
    let epoch = BASE_EPOCH.saturating_add(up_secs);
    let secs_of_day = up_secs % 86_400;
    let hh = secs_of_day / 3600;
    let mm = (secs_of_day % 3600) / 60;
    let ss = secs_of_day % 60;

    for a in args {
        if let Some(fmt) = a.strip_prefix('+') {
            let mut out = String::new();
            let bytes = fmt.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'%' && i + 1 < bytes.len() {
                    match bytes[i + 1] {
                        b's' => {
                            let _ = write!(out, "{}", epoch);
                        }
                        b'Y' => out.push_str("2025"),
                        b'm' => out.push_str("01"),
                        b'd' => out.push_str("01"),
                        b'H' => {
                            let _ = write!(out, "{:02}", hh);
                        }
                        b'M' => {
                            let _ = write!(out, "{:02}", mm);
                        }
                        b'S' => {
                            let _ = write!(out, "{:02}", ss);
                        }
                        b'%' => out.push('%'),
                        other => {
                            out.push('%');
                            out.push(other as char);
                        }
                    }
                    i += 2;
                } else {
                    out.push(bytes[i] as char);
                    i += 1;
                }
            }
            out.push('\n');
            return (out, 0);
        }
    }

    (
        format!("Wed Jan 01 {:02}:{:02}:{:02} UTC 2025\n", hh, mm, ss),
        0,
    )
}

fn cmd_free(args: &[String]) -> (String, i32) {
    let st = alloc_heap::stats();
    let human = args.iter().any(|a| a == "-h");
    let mb = args.iter().any(|a| a == "-m");
    let bytes_mode = args.iter().any(|a| a == "-b");

    let mut out = String::new();
    let _ = writeln!(
        out,
        "              total        used        free      shared  buff/cache   available"
    );
    if human {
        let _ = writeln!(
            out,
            "Mem:          {:>5}       {:>5}       {:>5}          0B          0B       {:>5}",
            format_human_bytes(st.total_bytes as u64),
            format_human_bytes(st.used_bytes as u64),
            format_human_bytes(st.free_bytes as u64),
            format_human_bytes(st.free_bytes as u64),
        );
        let _ = writeln!(out, "Swap:            0B          0B          0B");
    } else {
        let div = if bytes_mode {
            1
        } else if mb {
            1024 * 1024
        } else {
            1024
        };
        let _ = writeln!(
            out,
            "Mem:      {:>9}   {:>9}   {:>9}           0           0   {:>9}",
            st.total_bytes / div,
            st.used_bytes / div,
            st.free_bytes / div,
            st.free_bytes / div
        );
        let _ = writeln!(out, "Swap:             0           0           0");
    }
    (out, 0)
}

fn cmd_ps() -> (String, i32) {
    let secs = gic::uptime_ms() / 1000;
    let mm = secs / 60;
    let ss = secs % 60;
    let mut out = String::from("  PID TTY      STAT   TIME COMMAND\n");
    let _ = writeln!(out, "    0 ?        S    {:02}:{:02} [kidle/arm64-el{}]", mm, ss, crate::current_el());
    let _ = writeln!(out, "    1 ttyAMA0  Ss   {:02}:{:02} /sbin/wmos-init", mm, ss);
    let _ = writeln!(out, "    2 ttyAMA0  R+   {:02}:{:02} /bin/wsh --arm64", mm, ss);
    (out, 0)
}

fn cmd_sw_vers(args: &[String]) -> (String, i32) {
    if args.is_empty() {
        return (
            String::from(
                "ProductName:\t\tWMOS\nProductVersion:\t\t76.0.0\nBuildVersion:\t\tWMOS72A64\n",
            ),
            0,
        );
    }
    match args[0].as_str() {
        "-productName" => (String::from("WMOS\n"), 0),
        "-productVersion" => (String::from("76.0.0\n"), 0),
        "-buildVersion" => (String::from("WMOS72A64\n"), 0),
        other => (format!("sw_vers: unrecognized option '{}'\n", other), 1),
    }
}

fn sysctl_entries() -> Vec<(&'static str, String)> {
    let el = crate::current_el();
    let midr = crate::midr_el1();
    let freq = crate::cntfrq_el0();
    let hst = alloc_heap::stats();
    let host = read_hostname();
    vec![
        ("hw.ncpu", String::from("1")),
        ("hw.activecpu", String::from("1")),
        ("hw.logicalcpu", String::from("1")),
        ("hw.physicalcpu", String::from("1")),
        ("hw.machine", String::from("aarch64")),
        ("hw.pagesize", String::from("4096")),
        ("hw.memsize", String::from("134217728")),
        ("hw.heapsize", format!("{}", hst.total_bytes)),
        ("hw.cpufrequency", format!("{}", freq)),
        ("kern.ostype", String::from("WMOS")),
        ("kern.osrelease", String::from("76.0.0-aarch64")),
        (
            "kern.version",
            format!("WMOS Kernel Version 76.0.0: ARM64 EL{}", el),
        ),
        ("kern.hostname", host),
        ("kern.arch", String::from("aarch64")),
        ("machdep.cpu.brand_string", decode_cpu_brand(midr, el)),
        (
            "vm.mmu_enabled",
            String::from(if mmu_live::is_mmu_enabled() { "1" } else { "0" }),
        ),
    ]
}

fn cmd_sysctl(args: &[String]) -> (String, i32) {
    let mut show_all = false;
    let mut values_only = false;
    let mut keys: Vec<&str> = Vec::new();
    for a in args {
        if a == "-a" {
            show_all = true;
        } else if a == "-n" {
            values_only = true;
        } else if a == "-e" {
            // Ignore unknown key errors flag
        } else {
            keys.push(a.as_str());
        }
    }

    let entries = sysctl_entries();
    let mut out = String::new();
    if show_all || keys.is_empty() {
        for (k, v) in entries {
            if values_only {
                let _ = writeln!(out, "{}", v);
            } else {
                let _ = writeln!(out, "{}: {}", k, v);
            }
        }
        return (out, 0);
    }

    let mut code = 0i32;
    for key in keys {
        if let Some((k, v)) = entries.iter().find(|(ek, _)| *ek == key) {
            if values_only {
                let _ = writeln!(out, "{}", v);
            } else {
                let _ = writeln!(out, "{}: {}", k, v);
            }
        } else {
            let _ = writeln!(out, "sysctl: unknown oid '{}'", key);
            code = 1;
        }
    }
    (out, code)
}

fn cmd_vm_stat() -> (String, i32) {
    let st = alloc_heap::stats();
    let mmu_on = mmu_live::is_mmu_enabled();
    let irqs = exc::irq_count();
    let faults = exc::sync_fault_count();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Mach Virtual Memory Statistics: (page size of 4096 bytes)"
    );
    let _ = writeln!(out, "Pages free:                             {}.", st.free_bytes / 4096);
    let _ = writeln!(out, "Pages active:                           {}.", st.used_bytes / 4096);
    let _ = writeln!(out, "Pages total (kernel heap):              {}.", st.total_bytes / 4096);
    let _ = writeln!(out, "Heap allocations:                       {}.", st.alloc_count);
    let _ = writeln!(out, "Heap frees:                             {}.", st.free_count);
    let _ = writeln!(out, "MMU Stage-1 enabled:                    {}.", mmu_on);
    let _ = writeln!(out, "EL1 IRQs dispatched:                    {}.", irqs);
    let _ = writeln!(out, "EL1 synchronous faults:                 {}.", faults);
    (out, 0)
}

fn cmd_diskutil(args: &[String]) -> (String, i32) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    let (vfs_files, vfs_bytes) = vfs::usage_bytes("/").unwrap_or((0, 0));
    let blk_opt = virtio_blk::info();
    let mut out = String::new();

    match sub {
        "list" => {
            if let Some(blk) = blk_opt {
                let cap_bytes = blk.sectors.saturating_mul(512);
                let _ = writeln!(out, "/dev/disk0 (internal, virtual, virtio-blk):");
                let _ = writeln!(out, "   #:                       TYPE NAME                    SIZE       IDENTIFIER");
                let _ = writeln!(
                    out,
                    "   0:     VirtIO_Block_Device   *WMOS-ARM64-BLK          {:<10} disk0",
                    format_human_bytes(cap_bytes)
                );
            } else {
                let _ = writeln!(out, "/dev/disk0 (internal, virtual, virtio-blk): not attached");
            }
            let _ = writeln!(out, "/dev/disk1 (synthesized, ramfs):");
            let _ = writeln!(
                out,
                "   0:     WMOS_Unified_VFS      *root                    {:<10} disk1 ({} files)",
                format_human_bytes(vfs_bytes as u64),
                vfs_files
            );
            (out, 0)
        }
        "info" => {
            let dev = args.get(1).map(|s| s.as_str()).unwrap_or("/dev/disk0");
            if dev.contains("disk1") || dev == "/" {
                let _ = writeln!(out, "   Device Identifier:         disk1");
                let _ = writeln!(out, "   Mount Point:               /");
                let _ = writeln!(out, "   File System Personality:   WMOS Unified VFS");
                let _ = writeln!(out, "   Files Stored:              {}", vfs_files);
                let _ = writeln!(out, "   Bytes Used:                {} ({})", vfs_bytes, format_human_bytes(vfs_bytes as u64));
                return (out, 0);
            }
            if let Some(blk) = blk_opt {
                let cap_bytes = blk.sectors.saturating_mul(512);
                let _ = writeln!(out, "   Device Identifier:         disk0");
                let _ = writeln!(out, "   Device Node:               /dev/disk0");
                let _ = writeln!(out, "   Protocol:                  VirtIO-MMIO v{}", blk.mmio_version);
                let _ = writeln!(out, "   MMIO Base:                 {:#010x}", blk.mmio_base);
                let _ = writeln!(out, "   Disk Size:                 {} ({} sectors x 512 B)", format_human_bytes(cap_bytes), blk.sectors);
                let _ = writeln!(out, "   Solid State:               Yes (Virtual)");
            } else {
                let _ = writeln!(out, "   Device Identifier:         disk0");
                let _ = writeln!(out, "   Status:                    No VirtIO-Blk device attached");
            }
            (out, 0)
        }
        other => (format!("diskutil: unsupported verb '{}' (use list | info)\n", other), 1),
    }
}

fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

fn cmd_ifconfig(args: &[String]) -> (String, i32) {
    let filter = args.first().map(|s| s.as_str());
    let net_opt = virtio_net::info();
    let mut out = String::new();

    if filter.is_none() || filter == Some("lo0") || filter == Some("lo") {
        let _ = writeln!(out, "lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384");
        let _ = writeln!(out, "\tinet 127.0.0.1 netmask 0xff000000");
        let _ = writeln!(out, "\tstatus: active");
    }
    if filter.is_none() || filter == Some("en0") || filter == Some("eth0") {
        if let Some(n) = net_opt {
            let _ = writeln!(out, "en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500");
            let _ = writeln!(out, "\tether {}", format_mac(n.mac));
            let _ = writeln!(out, "\tinet 10.0.2.15 netmask 0xffffff00 broadcast 10.0.2.255");
            let _ = writeln!(out, "\tmedia: VirtIO-MMIO v{} ({:#010x})", n.mmio_version, n.mmio_base);
            let _ = writeln!(out, "\tstatus: active");
        } else {
            let _ = writeln!(out, "en0: flags=8802<BROADCAST,SIMPLEX,MULTICAST> mtu 1500");
            let _ = writeln!(out, "\tether 00:00:00:00:00:00");
            let _ = writeln!(out, "\tstatus: inactive (no virtio-net)");
        }
    }
    if out.is_empty() {
        return (
            format!("ifconfig: interface {} does not exist\n", filter.unwrap_or("")),
            1,
        );
    }
    (out, 0)
}

fn cmd_ip(args: &[String]) -> (String, i32) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("addr");
    let net_opt = virtio_net::info();
    let mut out = String::new();

    match sub {
        "a" | "addr" | "address" => {
            let _ = writeln!(out, "1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 state UNKNOWN");
            let _ = writeln!(out, "    link/loopback 00:00:00:00:00:00 brd 00:00:00:00:00:00");
            let _ = writeln!(out, "    inet 127.0.0.1/8 scope host lo");
            if let Some(n) = net_opt {
                let _ = writeln!(out, "2: eth0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 state UP");
                let _ = writeln!(out, "    link/ether {} brd ff:ff:ff:ff:ff:ff", format_mac(n.mac));
                let _ = writeln!(out, "    inet 10.0.2.15/24 brd 10.0.2.255 scope global eth0");
            } else {
                let _ = writeln!(out, "2: eth0: <BROADCAST,MULTICAST> mtu 1500 state DOWN");
                let _ = writeln!(out, "    link/ether 00:00:00:00:00:00 brd ff:ff:ff:ff:ff:ff");
            }
            (out, 0)
        }
        "l" | "link" => {
            let _ = writeln!(out, "1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 state UNKNOWN");
            let _ = writeln!(out, "    link/loopback 00:00:00:00:00:00 brd 00:00:00:00:00:00");
            if let Some(n) = net_opt {
                let _ = writeln!(out, "2: eth0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 state UP");
                let _ = writeln!(out, "    link/ether {} brd ff:ff:ff:ff:ff:ff", format_mac(n.mac));
            } else {
                let _ = writeln!(out, "2: eth0: <BROADCAST,MULTICAST> mtu 1500 state DOWN");
                let _ = writeln!(out, "    link/ether 00:00:00:00:00:00 brd ff:ff:ff:ff:ff:ff");
            }
            (out, 0)
        }
        "r" | "route" => {
            if net_opt.is_some() {
                let _ = writeln!(out, "default via 10.0.2.2 dev eth0");
                let _ = writeln!(out, "10.0.2.0/24 dev eth0 proto kernel scope link src 10.0.2.15");
            }
            let _ = writeln!(out, "127.0.0.0/8 dev lo scope host");
            (out, 0)
        }
        other => (
            format!("ip: unsupported object '{}' (use addr | link | route)\n", other),
            1,
        ),
    }
}

// ---------------------------------------------------------------------------
// 8. Boot & Host Self-Test Suite (`shell_compat_v72_selftest`)
// ---------------------------------------------------------------------------

/// Verifies POSIX parser/scripting, Linux CLI, macOS CLI, and zero-regression markers.
/// Cleans up `/tmp/.v72_arm` before returning.
pub fn shell_compat_v72_selftest() -> bool {
    vfs::init();
    let _ = vfs::remove_recursive("/tmp/.v72_arm");

    let ok = run_selftest_inner();
    let _ = vfs::remove_recursive("/tmp/.v72_arm");
    ok
}

fn run_selftest_inner() -> bool {
    let mut sh = ArmShellState::new();
    let mut run = |line: &str| exec_line(&mut sh, line, |_, _| None);

    // 1. Parser: &&, ||, ;, comments, quotes, $VAR, ${VAR:-def}, ${#VAR}, $?, $((expr))
    let r = run("true && echo ok1 # trailing comment");
    if r.exit_code != 0 || r.stdout.trim() != "ok1" {
        return false;
    }
    let r = run("false && echo bad || echo ok2");
    if r.exit_code != 0 || r.stdout.trim() != "ok2" {
        return false;
    }
    let r = run("export V72=arm64; echo \"${V72}:${UNSET_X:-fallback}:${#V72}:$((2+3*4)):$?\"");
    if r.exit_code != 0 || r.stdout.trim() != "arm64:fallback:5:14:0" {
        return false;
    }
    let r = run("echo 'literal $V72 $((1+1))'");
    if r.stdout.trim() != "literal $V72 $((1+1))" {
        return false;
    }
    let r = run("echo $(((2 + 3) * 4 - 6 / 2))");
    if r.stdout.trim() != "17" {
        return false;
    }

    // 2. Redirections (> / >> / < / <<<), mkdir -p, cp, mv, find, stat, du
    if run("mkdir -p /tmp/.v72_arm/sub").exit_code != 0 {
        return false;
    }
    if run("echo alpha > /tmp/.v72_arm/a.txt && echo beta >> /tmp/.v72_arm/a.txt").exit_code != 0 {
        return false;
    }
    let r = run("cat < /tmp/.v72_arm/a.txt");
    if r.exit_code != 0 || r.stdout != "alpha\nbeta\n" {
        return false;
    }
    let r = run("wc -l <<< 'one line'");
    if r.exit_code != 0 || r.stdout.trim() != "1" {
        return false;
    }
    if run("cp /tmp/.v72_arm/a.txt /tmp/.v72_arm/sub/b.txt").exit_code != 0 {
        return false;
    }

    // 3. Scripting: if / else / fi, test / [ ] / [[ ]], for / in / do / done
    let r = run("if [ -f /tmp/.v72_arm/sub/b.txt ]; then echo found; else echo miss; fi");
    if r.exit_code != 0 || r.stdout.trim() != "found" {
        return false;
    }
    let r = run("if [[ ! -d /tmp/.v72_arm/sub/b.txt && 10 -gt 3 ]]; then echo pass; fi");
    if r.exit_code != 0 || r.stdout.trim() != "pass" {
        return false;
    }
    let r = run("for x in 1 2 3; do echo -n \"$x,\"; done");
    if r.exit_code != 0 || r.stdout != "1,2,3," {
        return false;
    }

    // 4. Pipelines & Linux text/hash commands: grep, sort -n -u, uniq, tr, cut, sed, base64, sha256sum, md5sum
    let r = run("printf '10\n2\n10\n5\n' | sort -n -u | tr '\\n' ','");
    if r.exit_code != 0 || r.stdout != "2,5,10," {
        return false;
    }
    let r = run("printf 'foo one\nFOO two\nbar three\n' | grep -i foo | sed 's/foo/baz/gi' | wc -l");
    if r.exit_code != 0 || r.stdout.trim() != "2" {
        return false;
    }
    let r = run("echo -n 'hello-arm64' | base64 | base64 -d");
    if r.exit_code != 0 || r.stdout != "hello-arm64" {
        return false;
    }
    let r = run("echo -n abc | sha256sum");
    if r.exit_code != 0
        || !r
            .stdout
            .starts_with("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    {
        return false;
    }
    let r = run("echo -n abc | md5sum");
    if r.exit_code != 0 || !r.stdout.starts_with("900150983cd24fb0d6963f7d28e17f72") {
        return false;
    }
    if hex_string(&md5_digest(b"")) != "d41d8cd98f00b204e9800998ecf8427e" {
        return false;
    }
    let r = run("echo 'a,b,c' | cut -d , -f 2");
    if r.exit_code != 0 || r.stdout.trim() != "b" {
        return false;
    }

    // 5. Linux system & network commands: free -h, ip addr, df -h, find
    let r = run("free -h");
    if r.exit_code != 0 || !r.stdout.contains("Mem:") {
        return false;
    }
    let r = run("ip addr");
    if r.exit_code != 0 || !r.stdout.contains("127.0.0.1/8") || !r.stdout.contains("eth0") {
        return false;
    }
    let r = run("find /tmp/.v72_arm -name '*.txt' -type f");
    if r.exit_code != 0 || !r.stdout.contains("/tmp/.v72_arm/sub/b.txt") {
        return false;
    }

    // 6. macOS commands: sw_vers, sysctl, vm_stat, diskutil, shasum, md5, ifconfig
    let r = run("sw_vers -productVersion");
    if r.exit_code != 0 || r.stdout.trim() != "76.0.0" {
        return false;
    }
    let r = run("sysctl -n hw.ncpu");
    if r.exit_code != 0 || r.stdout.trim() != "1" {
        return false;
    }
    let r = run("sysctl -n kern.ostype");
    if r.exit_code != 0 || r.stdout.trim() != "WMOS" {
        return false;
    }
    let r = run("vm_stat");
    if r.exit_code != 0 || !r.stdout.contains("Pages free:") || !r.stdout.contains("MMU Stage-1") {
        return false;
    }
    let r = run("diskutil list");
    if r.exit_code != 0 || !r.stdout.contains("/dev/disk0") || !r.stdout.contains("/dev/disk1") {
        return false;
    }
    let r = run("echo -n abc | shasum -a 256");
    if r.exit_code != 0
        || !r
            .stdout
            .starts_with("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    {
        return false;
    }
    let r = run("ifconfig lo0");
    if r.exit_code != 0 || !r.stdout.contains("127.0.0.1") {
        return false;
    }

    // 7. Zero-regression check for verify-qemu.sh ARM64 markers
    let r = run("uname");
    if r.exit_code != 0 || !r.stdout.contains("WMOS aarch64 v76.0.0") {
        return false;
    }
    let r = run("ls /proc");
    if r.exit_code != 0 || !r.stdout.contains("[wmos-arm64] ls /proc entries=4") {
        return false;
    }
    let r = run("cat /proc/version");
    if r.exit_code != 0 || !r.stdout.contains("[wmos-arm64] cat /proc/version ok") {
        return false;
    }

    // 8. Directory navigation builtins (cd, pwd, pushd, popd, dirs)
    let r = run("cd /etc && pwd && pushd /home/wmos && popd && cd /");
    if r.exit_code != 0 || !r.stdout.contains("/etc") || sh.cwd != "/" {
        return false;
    }

    true
}
