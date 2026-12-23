//! Parser helpers on top of the C-family preprocessor (`util/cf-parser.h`).

use crate::cf_lexer::{CfKind, CfLexer, CfPreprocessor, CfToken};
use crate::lexer::{ErrorData, StrRef, ERROR};
use crate::mem::{replace, text};
use std::ffi::{c_char, c_int};
use std::ptr;

#[repr(C)]
pub struct CfParser {
    lexer: CfLexer,
    preprocessor: CfPreprocessor,
    errors: ErrorData,
    current: *mut CfToken,
}

/// Why a token could not be read. The error is in the list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unexpected {
    /// The parser moved to a token where it can continue.
    Continue,
    End,
}

pub struct Parsed<T> {
    /// `None` if there were errors
    pub result: Option<T>,
    /// Errors and warnings, one per line
    pub messages: Vec<u8>,
}

/// # Safety
/// `parser` must have been given tokens. This holds for the functions here.
unsafe fn token(parser: &CfParser) -> CfToken {
    // SAFETY: guaranteed by the caller.
    unsafe { *parser.current }
}

impl CfParser {
    /// Calls `parse` with a parser at the first token of `source`. The parser stays in
    /// one place, which its tokens rely on.
    pub fn run<T>(source: &[u8], file: &[u8], parse: impl FnOnce(&mut Self) -> T) -> Parsed<T> {
        let mut parser = Self {
            lexer: CfLexer::new(),
            preprocessor: CfPreprocessor::new(),
            errors: ErrorData::new(),
            current: ptr::null_mut(),
        };
        let mut result = None;
        if !source.is_empty() && parser.lexer.lex(source, Some(file)) {
            let (lexer, errors) = (&raw mut parser.lexer, &raw mut parser.errors);
            // SAFETY: both outlive the preprocessor.
            if unsafe { parser.preprocessor.process(lexer, errors) } {
                parser.current = parser.preprocessor.tokens();
                result = Some(parse(&mut parser));
            }
        }
        let parsed = Parsed {
            result: result.filter(|_| !parser.errors.has_errors()),
            messages: parser.errors.report(),
        };
        parser.preprocessor.free();
        parser.lexer.free();
        parser.errors.free();
        parsed
    }

    pub fn token(&self) -> CfToken {
        // SAFETY: `run` sets the position before anything can use the parser.
        unsafe { token(self) }
    }

    fn add_error(&mut self, message: &[u8]) {
        // SAFETY: the lexers exist as long as the parser.
        let (file, position) = unsafe { self.token().location() };
        self.errors.add(file, position, message, ERROR);
    }

    pub fn error(&mut self, message: &str) {
        self.add_error(message.as_bytes());
    }

    pub fn expected(&mut self, what: &str) {
        self.error(&format!("Expected '{what}'"));
    }

    fn advance(&mut self) {
        if self.token().kind != CfKind::None {
            // SAFETY: the list ends with a token of kind `None`.
            self.current = unsafe { self.current.add(1) };
        }
    }

    /// Moves to the next token that is not whitespace. Returns false at the end.
    fn next(&mut self) -> bool {
        let blank = |kind| matches!(kind, CfKind::SpaceTab | CfKind::Newline);
        if !blank(self.token().kind) {
            self.advance();
        }
        while blank(self.token().kind) {
            self.advance();
        }
        self.token().kind != CfKind::None
    }

    pub fn next_valid(&mut self) -> Result<(), Unexpected> {
        if self.next() {
            return Ok(());
        }
        self.error("Unexpected EOF");
        Err(Unexpected::End)
    }

    /// Looks at the next token without moving.
    pub fn peek(&mut self) -> Result<CfToken, Unexpected> {
        let current = self.current;
        let found = self.next();
        let token = self.token();
        self.current = current;
        if found {
            return Ok(token);
        }
        self.error("Unexpected EOF");
        Err(Unexpected::End)
    }

    pub fn is(&self, text: &str) -> bool {
        // SAFETY: the lexers exist as long as the parser.
        unsafe { self.token().is(text.as_bytes()) }
    }

    /// Moves to the next of these tokens, outside of braces. Returns false at the end.
    pub fn go_to(&mut self, targets: &[&str]) -> bool {
        while self.next() {
            if targets.iter().any(|target| self.is(target)) {
                return true;
            }
            if self.is("{") && !self.pass_pair(b'{', b'}') {
                break;
            }
        }
        false
    }

    /// Checks the current token, and otherwise moves to one of `targets`.
    pub fn should_be(&mut self, text: &str, targets: &[&str]) -> Result<(), Unexpected> {
        if self.is(text) {
            return Ok(());
        }
        if !targets.is_empty() && !self.go_to(targets) {
            return Err(Unexpected::End);
        }
        self.expected(text);
        Err(Unexpected::Continue)
    }

    pub fn next_should_be(&mut self, text: &str, targets: &[&str]) -> Result<(), Unexpected> {
        self.next_valid()?;
        self.should_be(text, targets)
    }

    /// The current token if it is a name. Otherwise moves to `target`, if there is one.
    pub fn name(&mut self, what: &str, target: Option<&str>) -> Result<StrRef, Unexpected> {
        if self.token().kind == CfKind::Name {
            return Ok(self.token().text);
        }
        self.expected(what);
        if target.is_some_and(|target| !self.go_to(&[target])) {
            self.error("Unexpected EOF");
            return Err(Unexpected::End);
        }
        Err(Unexpected::Continue)
    }

    pub fn next_name(&mut self, what: &str, target: Option<&str>) -> Result<StrRef, Unexpected> {
        self.next_valid()?;
        self.name(what, target)
    }

    /// Moves past the bracket that closes the one at the current token. Returns false if
    /// the text ends first.
    fn pass_pair(&mut self, open: u8, close: u8) -> bool {
        // SAFETY: the lexers exist as long as the parser.
        let first = |token: CfToken| unsafe { token.text.first() };
        if self.token().kind != CfKind::Other || first(self.token()) != open {
            return self.token().kind != CfKind::None;
        }
        let mut depth = 0_usize;
        while self.token().kind != CfKind::None {
            let byte = first(self.token());
            let is_symbol = self.token().kind == CfKind::Other;
            self.advance();
            if byte == open && is_symbol {
                depth += 1;
            } else if byte == close {
                depth -= 1;
                if depth == 0 {
                    return true;
                }
            }
        }
        false
    }
}

#[no_mangle]
pub unsafe extern "C" fn cf_adderror(
    parser: *mut CfParser,
    message: *const c_char,
    level: c_int,
    val1: *const c_char,
    val2: *const c_char,
    val3: *const c_char,
) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let mut message = text(message).unwrap_or_default().to_vec();
        for (name, value) in [b"$1", b"$2", b"$3"].into_iter().zip([val1, val2, val3]) {
            if let Some(value) = text(value) {
                message = replace(&message, name, value);
            }
        }
        let (file, position) = token(&*parser).location();
        (*parser).errors.add(file, position, &message, level);
    }
}

#[no_mangle]
pub unsafe extern "C" fn cf_pass_pair(parser: *mut CfParser, open: c_char, close: c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe { (*parser).pass_pair(open as u8, close as u8) }
}
