//! Tokens and preprocessor for languages with C syntax (`util/cf-lexer.h`), which OBS
//! uses for effect files, shaders, themes and function declarations.
//!
//! The lexer joins lines that end in a backslash and turns comments into spaces. The
//! preprocessor handles `#include`, `#define`, `#undef` and conditions.

use crate::bmem::{bfree, bmalloc};
use crate::file;
use crate::lexer::{
    is_newline, is_space_or_tab, newline_size, position, ErrorData, Kind, Lexer, StrRef, Token, Tokens, ERROR, WARNING,
};
use crate::mem::{self, text, Array};
use std::ffi::{c_char, c_int, c_ulong};
use std::fs::File;
use std::{ptr, slice};

extern "C" {
    fn strtoul(text: *const c_char, end: *mut *mut c_char, base: c_int) -> c_ulong;
}

/// Includes and macros inside one another. C had no limit, and crashed on macros and
/// files that contain themselves.
const MAX_DEPTH: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub enum CfKind {
    None,
    Name,
    Number,
    SpaceTab,
    Newline,
    String,
    Other,
}

/// The end of a list has kind `None`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CfToken {
    /// Where the token was read, or null for definitions made by the program.
    pub lexer: *const CfLexer,
    /// The text after joining lines
    pub text: StrRef,
    /// The text in the original file
    pub unmerged: StrRef,
    pub kind: CfKind,
}

impl CfToken {
    const END: Self = Self {
        lexer: ptr::null(),
        text: StrRef::EMPTY,
        unmerged: StrRef::EMPTY,
        kind: CfKind::None,
    };

    /// File, row and column.
    ///
    /// # Safety
    /// The lexer must still exist. This holds for all functions here.
    pub unsafe fn location(&self) -> (*const c_char, (u32, u32)) {
        // SAFETY: guaranteed by the caller.
        match unsafe { self.lexer.as_ref() } {
            // SAFETY: the lexer owns its text.
            Some(lexer) => (lexer.file, unsafe { position(lexer.base.text, self.unmerged.array) }),
            None => (ptr::null(), (1, 1)),
        }
    }

    pub unsafe fn is(&self, text: &[u8]) -> bool {
        // SAFETY: guaranteed by the caller.
        unsafe { self.text.bytes() == text }
    }

    unsafe fn is_symbol(&self, symbol: u8) -> bool {
        // SAFETY: guaranteed by the caller.
        self.kind == CfKind::Other && unsafe { self.text.first() } == symbol
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CfLexer {
    file: *mut c_char,
    base: Lexer,
    /// The text after joining lines, which the tokens refer to
    reformatted: *mut c_char,
    write_offset: *mut c_char,
    tokens: Array<CfToken>,
    /// A comment was not closed
    unexpected_eof: bool,
}

impl CfLexer {
    pub const fn new() -> Self {
        Self {
            file: ptr::null_mut(),
            base: Lexer::new(),
            reformatted: ptr::null_mut(),
            write_offset: ptr::null_mut(),
            tokens: Array::new(),
            unexpected_eof: false,
        }
    }

    pub fn free(&mut self) {
        // SAFETY: the strings are null or belong to this lexer.
        unsafe {
            bfree(self.file.cast());
            bfree(self.reformatted.cast());
            bfree(self.base.text.cast());
        }
        self.tokens.free();
        *self = Self::new();
    }

    /// Reads the tokens of `source`, followed by an end token. Returns false if a comment
    /// is not closed.
    ///
    /// The tokens point to this lexer, so it must stay where it is.
    pub fn lex(&mut self, source: &[u8], file: Option<&[u8]>) -> bool {
        self.free();
        self.file = file.map_or(ptr::null_mut(), mem::string);
        self.base.text = mem::string(source);
        // SAFETY: the copy has the length of the source. The merged text is never longer.
        let (tokens, reformatted, merged) = unsafe {
            let reformatted: *mut c_char = bmalloc(source.len() + 1).cast();
            let text = slice::from_raw_parts(self.base.text.cast(), source.len());
            let merged = slice::from_raw_parts_mut(reformatted.cast(), source.len() + 1);
            (Tokens::new(text), reformatted, merged)
        };
        merged.fill(0);
        let mut reader = Reader {
            tokens,
            merged,
            written: 0,
            unexpected_eof: false,
            line: Line::Start,
        };

        while let Some(piece) = reader.next() {
            let token = CfToken {
                lexer: self,
                text: StrRef {
                    array: reformatted.wrapping_add(piece.merged_start),
                    len: reader.written - piece.merged_start,
                },
                unmerged: StrRef {
                    array: self.base.text.wrapping_add(piece.start),
                    len: piece.unmerged_len,
                },
                kind: piece.kind,
            };
            reader.line = reader
                .line
                .after(piece.kind, &reader.merged[piece.merged_start..reader.written]);
            match self.tokens.as_mut_slice().last_mut() {
                Some(last) if last.kind == CfKind::SpaceTab && token.kind == CfKind::SpaceTab => {
                    last.text.extend(&token.text);
                    last.unmerged.extend(&token.unmerged);
                }
                _ => self.tokens.push(token),
            }
        }

        self.reformatted = reformatted;
        self.write_offset = reformatted.wrapping_add(reader.written);
        self.base.offset = self.base.text.wrapping_add(reader.tokens.at);
        self.unexpected_eof = reader.unexpected_eof;
        self.tokens.push(CfToken {
            lexer: self,
            text: StrRef {
                array: self.write_offset,
                len: 0,
            },
            unmerged: StrRef {
                array: self.base.offset,
                len: 0,
            },
            kind: CfKind::None,
        });
        !self.unexpected_eof
    }
}

/// What came before on this line, to recognise `#include <file>`.
#[derive(Clone, Copy, PartialEq)]
enum Line {
    /// Nothing but whitespace
    Start,
    Hash,
    Include,
    Other,
}

impl Line {
    fn after(self, kind: CfKind, text: &[u8]) -> Self {
        match (self, kind, text) {
            (_, CfKind::Newline, _) => Self::Start,
            (line, CfKind::SpaceTab, _) => line,
            (Self::Start, _, b"#") => Self::Hash,
            (Self::Hash, _, b"include" | b"import") => Self::Include,
            _ => Self::Other,
        }
    }
}

/// A token whose text ends where the reader has written to.
struct Piece {
    start: usize,
    merged_start: usize,
    unmerged_len: usize,
    kind: CfKind,
}

struct Reader<'a> {
    tokens: Tokens<'a>,
    merged: &'a mut [u8],
    written: usize,
    unexpected_eof: bool,
    line: Line,
}

impl Reader<'_> {
    fn write(&mut self, bytes: &[u8]) {
        self.merged[self.written..self.written + bytes.len()].copy_from_slice(bytes);
        self.written += bytes.len();
    }

    /// Passes any line breaks after a backslash.
    fn after_splices(&self, mut at: usize) -> usize {
        while self.tokens.byte(at) == b'\\' && is_newline(self.tokens.byte(at + 1)) {
            at += 1 + newline_size(self.tokens.byte(at + 1), self.tokens.byte(at + 2));
        }
        at
    }

    fn next(&mut self) -> Option<Piece> {
        let merged_start = self.written;
        // The first part of the token and the kind it gives to the whole
        let mut first: Option<(Token, Kind)> = None;

        while let Some(token) = self.tokens.next() {
            let byte = self.tokens.first(token);
            let after = self.after_splices(token.start);
            if after != token.start {
                // Further splices are found again as tokens, which makes no difference.
                self.tokens.at = after;
                continue;
            }
            let kind = if byte == b'_' { Kind::Alpha } else { token.kind };

            match &mut first {
                None => {
                    if let Some(kind) = self.comment_or_string(token, byte) {
                        return Some(Piece {
                            start: token.start,
                            merged_start,
                            // C counts the opening quote twice.
                            unmerged_len: self.tokens.at - token.start + usize::from(kind == CfKind::String),
                            kind,
                        });
                    }
                    first = Some((token, kind));
                }
                Some((start, whole)) => {
                    let start_byte = self.tokens.first(*start);
                    let joins = match *whole {
                        Kind::Alpha => matches!(kind, Kind::Alpha | Kind::Digit),
                        Kind::Digit => matches!(kind, Kind::Alpha | Kind::Digit) || byte == b'.',
                        Kind::Whitespace => is_space_or_tab(start_byte) && is_space_or_tab(byte),
                        Kind::Other if start_byte == b'.' && kind == Kind::Digit => {
                            *whole = Kind::Digit;
                            true
                        }
                        Kind::Other | Kind::None => false,
                    };
                    if !joins {
                        self.tokens.at = token.start;
                        break;
                    }
                }
            }
            let text = self.tokens.text;
            self.write(&text[token.start..token.end]);
        }

        let (start, whole) = first?;
        Some(Piece {
            start: start.start,
            merged_start,
            unmerged_len: self.tokens.at - start.start,
            kind: match whole {
                Kind::Alpha => CfKind::Name,
                Kind::Digit => CfKind::Number,
                Kind::Whitespace if is_newline(self.tokens.first(start)) => CfKind::Newline,
                Kind::Whitespace => CfKind::SpaceTab,
                Kind::Other | Kind::None => CfKind::Other,
            },
        })
    }

    fn comment_or_string(&mut self, token: Token, byte: u8) -> Option<CfKind> {
        let after = self.after_splices(token.end);
        match (byte, self.tokens.byte(after)) {
            (b'/', b'/') => {
                self.write(b" ");
                self.line_comment(after);
                Some(CfKind::SpaceTab)
            }
            (b'/', b'*') => {
                self.write(b" ");
                self.block_comment(after);
                Some(CfKind::SpaceTab)
            }
            (b'<', _) if self.line == Line::Include => {
                self.string(token, b'>', false);
                Some(CfKind::String)
            }
            (b'"' | b'\'', _) => {
                self.string(token, byte, self.line != Line::Include);
                Some(CfKind::String)
            }
            _ => None,
        }
    }

    fn line_comment(&mut self, slash: usize) {
        let mut at = slash + 1;
        while !matches!(self.tokens.byte(at), 0 | b'\r' | b'\n') {
            at = self.after_splices(at) + 1;
        }
        self.tokens.at = at.min(self.tokens.text.len());
    }

    fn block_comment(&mut self, star: usize) {
        let mut at = star + 1;
        let mut after_star = false;
        while self.tokens.byte(at) != 0 {
            at = self.after_splices(at);
            let byte = self.tokens.byte(at);
            at += 1;
            if after_star && byte == b'/' {
                self.tokens.at = at;
                return;
            }
            after_star = byte == b'*';
        }
        self.unexpected_eof = true;
        self.tokens.at = self.tokens.text.len();
    }

    /// Copies a string that ends at the delimiter or the end of the line.
    fn string(&mut self, quote: Token, delimiter: u8, allow_escapes: bool) {
        self.write(&[self.tokens.first(quote)]);
        let mut escaped = false;
        let mut at = quote.end;
        loop {
            at = self.after_splices(at);
            let byte = self.tokens.byte(at);
            if byte == 0 || (is_newline(byte) && byte != delimiter) {
                break;
            }
            self.write(&[byte]);
            at += 1;
            if byte == delimiter && !escaped {
                break;
            }
            escaped = allow_escapes && byte == b'\\';
        }
        self.tokens.at = at;
    }
}

/// Appends the character for the escape sequence at `at`, after its backslash, and
/// returns the position after it.
///
/// # Safety
/// `literal` must be the start of a terminated string that contains `at`.
unsafe fn unescape(literal: *const c_char, at: usize, out: &mut Vec<u8>) -> usize {
    // SAFETY: guaranteed by the caller. If there is a character at `at`, what follows is
    // at least the terminator.
    let (byte, next) = unsafe {
        match *literal.add(at) as u8 {
            0 => return at,
            byte => (byte, literal.add(at + 1)),
        }
    };
    let (character, digits) = match byte {
        b'\'' | b'"' | b'?' | b'\\' => (byte, 0),
        b'0' => (0, 0),
        b'a' => (0x07, 0),
        b'b' => (0x08, 0),
        b'f' => (0x0C, 0),
        b'n' => (b'\n', 0),
        b'r' => (b'\r', 0),
        b't' => (b'\t', 0),
        b'v' => (0x0B, 0),
        // SAFETY: `next` is terminated.
        b'x' | b'X' => (unsafe { strtoul(next, ptr::null_mut(), 16) } as u8, 2),
        // SAFETY: as above.
        _ if unsafe { *next as u8 }.is_ascii_digit() => (unsafe { strtoul(next, ptr::null_mut(), 8) } as u8, 3),
        _ => return at + 1,
    };
    out.push(character);
    // SAFETY: stops at the terminator.
    at + 1 + unsafe { text(next) }.unwrap_or_default().len().min(digits)
}

/// Returns the contents of a quoted literal, or null if it is not one.
#[no_mangle]
pub unsafe extern "C" fn cf_literal_to_str(literal: *const c_char, count: usize) -> *mut c_char {
    // SAFETY: guaranteed by the caller.
    let whole = unsafe {
        match count {
            0 => text(literal).unwrap_or_default(),
            count => crate::bytes(literal.cast(), count),
        }
    };
    let [first @ (b'"' | b'\''), .., last] = whole else {
        return ptr::null_mut();
    };
    if first != last {
        return ptr::null_mut();
    }
    let mut out = Vec::with_capacity(whole.len());
    let mut at = 1;
    // One character for each byte between the quotes at most
    for _ in 2..whole.len() {
        // SAFETY: `at` has not passed the terminator.
        match unsafe { *literal.add(at) } as u8 {
            0 => break,
            // SAFETY: as above.
            b'\\' => at = unsafe { unescape(literal, at + 1, &mut out) },
            byte => {
                out.push(byte);
                at += 1;
            }
        }
    }
    mem::string(&out)
}

#[no_mangle]
pub unsafe extern "C" fn cf_lexer_init(lexer: *mut CfLexer) {
    // SAFETY: guaranteed by the caller.
    unsafe { lexer.write(CfLexer::new()) }
}

#[no_mangle]
pub unsafe extern "C" fn cf_lexer_free(lexer: *mut CfLexer) {
    // SAFETY: guaranteed by the caller.
    unsafe { (*lexer).free() }
}

#[no_mangle]
pub unsafe extern "C" fn cf_lexer_lex(lexer: *mut CfLexer, source: *const c_char, file: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe {
        match text(source).filter(|source| !source.is_empty()) {
            Some(source) => (*lexer).lex(source, text(file)),
            None => {
                (*lexer).free();
                false
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CfDef {
    name: CfToken,
    params: Array<CfToken>,
    tokens: Array<CfToken>,
    is_macro: bool,
}

impl CfDef {
    const fn new(name: CfToken) -> Self {
        Self {
            name,
            params: Array::new(),
            tokens: Array::new(),
            is_macro: false,
        }
    }

    fn free(&mut self) {
        self.name = CfToken::END;
        self.params.free();
        self.tokens.free();
    }
}

#[repr(C)]
pub struct CfPreprocessor {
    lexer: *mut CfLexer,
    errors: *mut ErrorData,
    defines: Array<CfDef>,
    sys_include_dirs: Array<*mut c_char>,
    /// Copies of the lexers of included files. The tokens point to the originals, so each
    /// original is found through the tokens of its copy.
    dependencies: Array<CfLexer>,
    tokens: Array<CfToken>,
    /// Inside a condition that is false
    ignore_state: bool,
}

/// A position in a list of tokens. At the end it stays on the end token.
#[derive(Clone, Copy)]
struct Cursor<'t> {
    tokens: &'t [CfToken],
    at: usize,
}

impl<'t> Cursor<'t> {
    /// # Safety
    /// The list must not be changed or freed while the cursor is in use.
    unsafe fn new(tokens: &Array<CfToken>) -> Self {
        // SAFETY: guaranteed by the caller.
        let tokens: &'t [CfToken] = unsafe { &*ptr::from_ref(tokens.as_slice()) };
        Self { tokens, at: 0 }
    }

    fn token(&self) -> CfToken {
        self.tokens.get(self.at).copied().unwrap_or(CfToken::END)
    }

    fn kind(&self) -> CfKind {
        self.token().kind
    }

    fn at_end(&self) -> bool {
        self.kind() == CfKind::None
    }

    fn advance(&mut self) {
        if !self.at_end() {
            self.at += 1;
        }
    }

    fn back(&mut self) {
        self.at = self.at.saturating_sub(1);
    }

    /// Moves to the next token that is not a space.
    fn next(&mut self) {
        self.advance();
        while self.kind() == CfKind::SpaceTab {
            self.advance();
        }
    }

    fn skip_line(&mut self) {
        while !matches!(self.kind(), CfKind::Newline | CfKind::None) {
            self.advance();
        }
    }

    fn skip_all(&mut self) {
        while !self.at_end() {
            self.advance();
        }
    }
}

/// The value of a macro parameter.
struct Argument {
    name: CfToken,
    tokens: Vec<CfToken>,
}

struct Preprocessor<'a> {
    state: &'a mut CfPreprocessor,
    depth: usize,
    /// The nesting limit was reached
    aborted: bool,
}

/// Names compare like C strings, so an empty name equals nothing.
fn same_name(a: &CfToken, b: &CfToken) -> bool {
    // SAFETY: tokens refer to text that lives as long as their lexer, and lexers live as
    // long as the preprocessor.
    let (a, b) = unsafe { (a.text.bytes(), b.text.bytes()) };
    a == b
}

/// Reads a number the way `%i` does.
fn parse_int(text: &[u8]) -> Option<c_int> {
    let (digits, base) = match text {
        [b'0', b'x' | b'X', rest @ ..] if rest.first().is_some_and(u8::is_ascii_hexdigit) => (rest, 16),
        [b'0', ..] => (text, 8),
        _ => (text, 10),
    };
    let mut digits = digits
        .iter()
        .map_while(|&byte| char::from(byte).to_digit(base))
        .peekable();
    digits.peek()?;
    let value = digits.fold(0_i64, |value, digit| {
        value.saturating_mul(base.into()).saturating_add(digit.into())
    });
    Some(value as c_int)
}

impl Preprocessor<'_> {
    fn add_message(&mut self, token: &CfToken, message: &[&[u8]], level: c_int) {
        if self.aborted {
            return;
        }
        // SAFETY: the lexers of all tokens exist while they are processed.
        let (file, position) = unsafe { token.location() };
        // SAFETY: the list is null or belongs to the caller of the preprocessor.
        if let Some(errors) = unsafe { self.state.errors.as_mut() } {
            errors.add(file, position, &message.concat(), level);
        }
    }

    fn error(&mut self, cursor: &Cursor, message: &str) {
        self.add_message(&cursor.token(), &[message.as_bytes()], ERROR);
    }

    /// Runs `inner` unless the nesting is too deep, which stops all processing.
    fn nested(&mut self, cursor: &mut Cursor, inner: impl FnOnce(&mut Self, &mut Cursor)) {
        if self.depth == MAX_DEPTH {
            self.error(cursor, "Includes, conditions or macros are nested too deeply");
            self.aborted = true;
        }
        if self.aborted {
            cursor.skip_all();
            return;
        }
        self.depth += 1;
        inner(self, cursor);
        self.depth -= 1;
    }

    fn definition(&self, name: &CfToken) -> Option<usize> {
        self.state
            .defines
            .as_slice()
            .iter()
            .position(|def| same_name(&def.name, name))
    }

    /// The number that a name stands for in a condition.
    fn defined_value(&self, name: &CfToken) -> Option<c_int> {
        let mut name = *name;
        for _ in 0..MAX_DEPTH {
            let def = self.state.defines.as_slice().get(self.definition(&name)?)?;
            let token = def
                .tokens
                .as_slice()
                .iter()
                .find(|token| token.kind != CfKind::SpaceTab)?;
            match token.kind {
                _ if def.is_macro => return None,
                // SAFETY: definitions refer to lexers that still exist.
                CfKind::Number => return parse_int(unsafe { token.text.bytes() }),
                CfKind::Name => name = *token,
                _ => return None,
            }
        }
        None
    }

    fn value(&self, cursor: &Cursor) -> Option<c_int> {
        let token = cursor.token();
        match token.kind {
            CfKind::Name => self.defined_value(&token),
            // SAFETY: the lexer of the token exists while it is processed.
            CfKind::Number => parse_int(unsafe { token.text.bytes() }),
            _ => None,
        }
    }

    fn include(&mut self, cursor: &mut Cursor) {
        if self.state.ignore_state {
            cursor.skip_line();
            return;
        }
        cursor.next();
        let token = cursor.token();
        if token.kind != CfKind::String {
            self.error(cursor, "Expected string");
            cursor.skip_line();
            return;
        }
        // SAFETY: the lexer of the token exists while it is processed.
        match unsafe { token.text.bytes() } {
            [b'<', .., b'>'] => {}
            [b'"', name @ .., b'"'] => {
                let name = name.to_vec();
                self.nested(cursor, |this, _| this.include_file(&token, &name));
            }
            _ => {
                self.error(cursor, "Invalid or incomplete string");
                cursor.skip_line();
                return;
            }
        }
        cursor.advance();
    }

    fn include_file(&mut self, token: &CfToken, name: &[u8]) {
        // Names are relative to the main file.
        // SAFETY: the main lexer exists, and its file name is null or terminated.
        let main = unsafe { self.state.lexer.as_ref().and_then(|lexer| text(lexer.file)) }.unwrap_or_default();
        let directory = memchr::memrchr(b'/', main).map_or(&main[..0], |slash| &main[..=slash]);
        let path = [directory, name].concat();

        // SAFETY: dependencies have a terminated file name or none.
        let same_file = |lexer: &&CfLexer| unsafe { text(lexer.file) } == Some(path.as_slice());
        let known = self
            .state
            .dependencies
            .as_slice()
            .iter()
            .find(same_file)
            .map(|lexer| lexer.tokens);
        if let Some(tokens) = known {
            // SAFETY: the tokens of dependencies do not change.
            let mut cursor = unsafe { Cursor::new(&tokens) };
            self.tokens(&mut cursor, false);
            return;
        }

        let source = File::open(file::from_bytes(&path)).and_then(file::read_text);
        let Ok(source) = source else {
            self.add_message(token, &[b"Could not open file '\"", name, b"\"'"], ERROR);
            return;
        };
        // SAFETY: the memory has the size of a lexer, and is initialised at once. It is
        // released in `cf_preprocessor_free`.
        let lexer = unsafe {
            let lexer: *mut CfLexer = bmalloc(size_of::<CfLexer>()).cast();
            lexer.write(CfLexer::new());
            &mut *lexer
        };
        lexer.lex(&source, Some(&path));
        // SAFETY: as above.
        let mut cursor = unsafe { Cursor::new(&lexer.tokens) };
        self.tokens(&mut cursor, false);
        self.state.dependencies.push(*lexer);
    }

    /// Reads the parameter names of a macro. The cursor is at the opening bracket.
    fn macro_params(&mut self, def: &mut CfDef, cursor: &mut Cursor) -> bool {
        def.is_macro = true;
        loop {
            cursor.next();
            if cursor.kind() != CfKind::Name {
                self.error(cursor, "Expected identifier");
                break;
            }
            def.params.push(cursor.token());

            cursor.next();
            // SAFETY: the lexer of the token exists while it is processed.
            let (comma, close) = unsafe { (cursor.token().is_symbol(b','), cursor.token().is_symbol(b')')) };
            if close {
                cursor.next();
                return true;
            }
            if !comma {
                self.error(cursor, "Expected ',' or ')'");
                break;
            }
        }
        cursor.skip_line();
        false
    }

    /// A space for between expanded macros
    fn space(&self, base: Option<&CfToken>) -> CfToken {
        let text = StrRef {
            array: c" ".as_ptr(),
            len: 1,
        };
        CfToken {
            lexer: base.map_or(self.state.lexer, |base| base.lexer.cast_mut()),
            text,
            unmerged: base.map_or(text, |base| base.unmerged),
            kind: CfKind::SpaceTab,
        }
    }

    fn define(&mut self, cursor: &mut Cursor) {
        if self.state.ignore_state {
            cursor.skip_line();
            return;
        }
        cursor.next();
        if cursor.kind() != CfKind::Name {
            self.error(cursor, "Expected identifier");
            cursor.skip_line();
            return;
        }
        let mut def = CfDef::new(cursor.token());
        def.tokens.push(self.space(None));
        cursor.next();
        // SAFETY: the lexer of the token exists while it is processed.
        if unsafe { cursor.token().text.first() } == b'(' && !self.macro_params(&mut def, cursor) {
            def.free();
            return;
        }
        while !matches!(cursor.kind(), CfKind::Newline | CfKind::None) {
            def.tokens.push(cursor.token());
            cursor.advance();
        }
        def.tokens.push(CfToken::END);
        def.tokens.push(self.space(None));
        self.state.defines.push(def);
    }

    fn undefine(&mut self, cursor: &mut Cursor) {
        if self.state.ignore_state {
            cursor.skip_line();
            return;
        }
        cursor.next();
        if cursor.kind() != CfKind::Name {
            self.error(cursor, "Expected identifier");
            cursor.skip_line();
            return;
        }
        self.state.remove_definition(&cursor.token());
        cursor.advance();
    }

    /// Processes one branch of a condition. Returns false if the text ends in it.
    fn branch(&mut self, ignore: bool, cursor: &mut Cursor) -> bool {
        cursor.next();
        if cursor.at_end() {
            return false;
        }
        let outer = self.state.ignore_state;
        self.state.ignore_state = outer || ignore;
        self.nested(cursor, |this, cursor| this.tokens(cursor, true));
        self.state.ignore_state = outer;
        if cursor.at_end() {
            self.error(cursor, "Unexpected end of file before #endif");
            return false;
        }
        true
    }

    /// Processes the branches after a condition, up to and including `#endif`.
    fn branches(&mut self, condition: bool, cursor: &mut Cursor) {
        if !self.branch(!condition, cursor) {
            return;
        }
        // SAFETY: the lexer of the token exists while it is processed.
        let (is_else, is_elif) = unsafe { (cursor.token().is(b"else"), cursor.token().is(b"elif")) };
        if is_elif && !condition {
            self.if_value(cursor);
            return;
        }
        if (is_else || is_elif) && !self.branch(condition, cursor) {
            return;
        }
        cursor.advance();
    }

    fn if_value(&mut self, cursor: &mut Cursor) {
        cursor.next();
        let Some(left) = self.value(cursor) else {
            return self.invalid_condition(cursor, "Expected identifier or number");
        };
        cursor.next();
        if cursor.kind() == CfKind::Newline {
            cursor.back();
            return self.branches(left != 0, cursor);
        }

        let mut comparator = Vec::new();
        while cursor.kind() == CfKind::Other {
            // SAFETY: the lexer of the token exists while it is processed.
            comparator.extend_from_slice(unsafe { cursor.token().text.bytes() });
            cursor.advance();
        }
        if comparator.is_empty() {
            return self.invalid_condition(cursor, "Expected comparator");
        }
        cursor.back();
        cursor.next();
        let Some(right) = self.value(cursor) else {
            return self.invalid_condition(cursor, "Expected identifier or number");
        };
        let condition = match comparator.as_slice() {
            b"==" => left == right,
            b">=" => left >= right,
            b"<=" => left <= right,
            b"!=" => left != right,
            b"<" => left < right,
            b">" => left > right,
            _ => return self.invalid_condition(cursor, "Expected comparator"),
        };
        self.branches(condition, cursor);
    }

    fn invalid_condition(&mut self, cursor: &mut Cursor, message: &str) {
        self.error(cursor, message);
        cursor.skip_line();
    }

    fn if_defined(&mut self, wanted: bool, cursor: &mut Cursor) {
        cursor.next();
        if cursor.kind() != CfKind::Name {
            return self.invalid_condition(cursor, "Expected identifier");
        }
        let condition = self.definition(&cursor.token()).is_some() == wanted;
        self.branches(condition, cursor);
    }

    /// Handles the directive after a `#`. Returns false if it ends the current branch.
    fn directive(&mut self, cursor: &mut Cursor, in_branch: bool) -> bool {
        let token = cursor.token();
        // SAFETY: the lexer of the token exists while it is processed.
        let name = unsafe { token.text.bytes() };
        match name {
            b"include" => self.include(cursor),
            b"define" => self.define(cursor),
            b"undef" => self.undefine(cursor),
            b"ifdef" => self.if_defined(true, cursor),
            b"ifndef" => self.if_defined(false, cursor),
            b"if" => self.if_value(cursor),
            b"else" | b"elif" | b"endif" if in_branch => return false,
            b"else" | b"elif" | b"endif" => {
                self.add_message(&token, &[b"#", name, b" outside of #if/#ifdef/#ifndef block"], ERROR);
                cursor.advance();
            }
            _ if token.kind != CfKind::Newline => cursor.advance(),
            _ => {}
        }
        true
    }

    fn expect(&mut self, cursor: &Cursor, expected: &str) {
        self.error(cursor, &format!("Expected {expected}"));
    }

    /// Reads one argument of a macro. Commas inside brackets are part of it.
    fn argument<'t>(&mut self, cursor: &mut Cursor<'t>, base: &CfToken, arguments: &[Argument]) -> Vec<CfToken> {
        let mut tokens = vec![self.space(Some(base))];
        let mut brackets = 0;
        while !cursor.at_end() {
            // SAFETY: the lexer of the token exists while it is processed.
            match unsafe { cursor.token().text.first() } {
                b'(' => brackets += 1,
                b')' | b',' if brackets == 0 => break,
                b')' => brackets -= 1,
                _ => {}
            }
            self.expand(&mut tokens, cursor, Some(base), arguments);
        }
        if cursor.at_end() {
            self.error(cursor, "Unexpected end of file");
        }
        tokens.push(self.space(Some(base)));
        tokens.push(CfToken::END);
        tokens
    }

    /// Reads the arguments of a macro. The cursor is at its name, and moves to the closing
    /// bracket.
    fn arguments(&mut self, cursor: &mut Cursor, def: &CfDef, base: &CfToken, outer: &[Argument]) -> Vec<Argument> {
        let mut arguments = Vec::new();
        cursor.advance();
        // SAFETY: the lexer of the token exists while it is processed.
        if !unsafe { cursor.token().is_symbol(b'(') } {
            self.expect(cursor, "'('");
            return arguments;
        }
        let params = def.params.as_slice();
        let mut count = 0;
        loop {
            cursor.advance();
            let tokens = self.argument(cursor, base, outer);
            // SAFETY: as above.
            let (comma, close) = unsafe { (cursor.token().is_symbol(b','), cursor.token().is_symbol(b')')) };
            if !comma && !close {
                self.expect(cursor, "',' or ')'");
                return arguments;
            }
            let blank = tokens
                .iter()
                .all(|token| matches!(token.kind, CfKind::None | CfKind::SpaceTab | CfKind::Newline));
            if blank && close && count == 0 && params.is_empty() {
                break;
            }
            if let Some(&name) = params.get(count) {
                arguments.push(Argument { name, tokens });
            }
            count += 1;
            if close {
                break;
            }
        }
        if count != params.len() {
            self.error(cursor, "Mismatching number of macro parameters");
        }
        arguments
    }

    /// Appends the token at the cursor, or what it stands for, and passes it. `base` is
    /// the token in the file that is being expanded.
    fn expand(&mut self, out: &mut Vec<CfToken>, cursor: &mut Cursor, base: Option<&CfToken>, arguments: &[Argument]) {
        if self.state.ignore_state {
            cursor.advance();
            return;
        }
        let token = cursor.token();
        let base = base.unwrap_or(&token);
        if token.kind == CfKind::Name {
            if let Some(argument) = arguments.iter().find(|argument| same_name(&argument.name, &token)) {
                let mut inner = Cursor {
                    tokens: &argument.tokens,
                    at: 0,
                };
                self.nested(cursor, |this, _| {
                    while !inner.at_end() {
                        this.expand(out, &mut inner, Some(base), &[]);
                    }
                });
                cursor.advance();
                return;
            }
            if let Some(index) = self.definition(&token) {
                let def = self.state.defines.as_slice()[index];
                self.nested(cursor, |this, cursor| {
                    let arguments = if def.is_macro {
                        this.arguments(cursor, &def, base, arguments)
                    } else {
                        Vec::new()
                    };
                    // SAFETY: definitions do not change while text is expanded.
                    let mut inner = unsafe { Cursor::new(&def.tokens) };
                    while !inner.at_end() {
                        this.expand(out, &mut inner, Some(base), &arguments);
                    }
                });
                cursor.advance();
                return;
            }
        }
        out.push(token);
        cursor.advance();
    }

    /// Processes text up to its end, or to the end of the current branch of a condition.
    fn tokens(&mut self, cursor: &mut Cursor, in_branch: bool) {
        let mut line_start = true;
        let mut after_directive = in_branch;
        let mut expanded = Vec::new();
        while !cursor.at_end() {
            if !matches!(cursor.kind(), CfKind::SpaceTab | CfKind::Newline) {
                if after_directive {
                    self.error(cursor, "Unexpected token after preprocessor, expected newline");
                    cursor.skip_line();
                    if cursor.at_end() {
                        break;
                    }
                }
                // SAFETY: the lexer of the token exists while it is processed.
                if line_start && unsafe { cursor.token().text.first() } == b'#' {
                    cursor.next();
                    after_directive = true;
                    if !self.directive(cursor, in_branch) {
                        break;
                    }
                    continue;
                }
                line_start = false;
            }
            if cursor.kind() == CfKind::Newline {
                line_start = true;
                after_directive = false;
            }
            self.expand(&mut expanded, cursor, None, &[]);
            self.state.tokens.extend(&expanded);
            expanded.clear();
        }
    }
}

impl CfPreprocessor {
    pub const fn new() -> Self {
        Self {
            lexer: ptr::null_mut(),
            errors: ptr::null_mut(),
            defines: Array::new(),
            sys_include_dirs: Array::new(),
            dependencies: Array::new(),
            tokens: Array::new(),
            ignore_state: false,
        }
    }

    pub fn tokens(&self) -> *mut CfToken {
        self.tokens.as_ptr()
    }

    pub fn free(&mut self) {
        for def in self.defines.as_mut_slice() {
            def.free();
        }
        for directory in self.sys_include_dirs.as_slice() {
            // SAFETY: the names belong to the preprocessor.
            unsafe { bfree(directory.cast()) };
        }
        for copy in self.dependencies.as_slice() {
            // Every lexer has at least an end token.
            if let Some(token) = copy.tokens.as_slice().last() {
                let lexer = token.lexer.cast_mut();
                // SAFETY: `include_file` allocated it, and nothing else frees it.
                unsafe {
                    (*lexer).free();
                    bfree(lexer.cast());
                }
            }
        }
        self.defines.free();
        self.sys_include_dirs.free();
        self.dependencies.free();
        self.tokens.free();
        *self = Self::new();
    }

    fn remove_definition(&mut self, name: &CfToken) {
        let found = self
            .defines
            .as_slice()
            .iter()
            .position(|def| same_name(&def.name, name));
        if let Some(index) = found {
            self.defines.as_mut_slice()[index].free();
            self.defines.remove(index);
        }
    }

    fn run(&mut self) -> Preprocessor<'_> {
        Preprocessor {
            state: self,
            depth: 0,
            aborted: false,
        }
    }

    /// Processes the tokens of a lexer. Returns false if it has none or a comment in it
    /// is not closed.
    ///
    /// # Safety
    /// The lexer and the list of errors must stay valid until the preprocessor is freed.
    pub unsafe fn process(&mut self, lexer: *mut CfLexer, errors: *mut ErrorData) -> bool {
        // SAFETY: guaranteed by the caller.
        let (tokens, unexpected_eof) = unsafe { ((*lexer).tokens, (*lexer).unexpected_eof) };
        if tokens.as_slice().is_empty() {
            return false;
        }
        self.errors = errors;
        self.lexer = lexer;
        // SAFETY: the tokens of the lexer do not change here.
        let mut cursor = unsafe { Cursor::new(&tokens) };
        self.run().tokens(&mut cursor, false);
        self.tokens.push(cursor.token());
        !unexpected_eof
    }
}

#[no_mangle]
pub unsafe extern "C" fn cf_preprocessor_init(preprocessor: *mut CfPreprocessor) {
    // SAFETY: guaranteed by the caller.
    unsafe { preprocessor.write(CfPreprocessor::new()) }
}

#[no_mangle]
pub unsafe extern "C" fn cf_preprocessor_free(preprocessor: *mut CfPreprocessor) {
    // SAFETY: guaranteed by the caller.
    unsafe { (*preprocessor).free() }
}

#[no_mangle]
pub unsafe extern "C" fn cf_preprocess(
    preprocessor: *mut CfPreprocessor,
    lexer: *mut CfLexer,
    errors: *mut ErrorData,
) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe { (*preprocessor).process(lexer, errors) }
}

/// Takes over the lists in `def`.
#[no_mangle]
pub unsafe extern "C" fn cf_preprocessor_add_def(preprocessor: *mut CfPreprocessor, def: *mut CfDef) {
    // SAFETY: guaranteed by the caller.
    let (state, def) = unsafe { (&mut *preprocessor, *def) };
    // SAFETY: the name is valid.
    let name = unsafe { def.name.text.bytes() };
    let existing = state
        .defines
        .as_slice()
        .iter()
        .position(|other| same_name(&other.name, &def.name));
    let Some(index) = existing else {
        state.defines.push(def);
        return;
    };
    let previous = state.defines.as_slice()[index].name;
    let mut run = state.run();
    run.add_message(&def.name, &[b"Token ", name, b" already defined"], WARNING);
    run.add_message(&previous, &[b"Previous definition of ", name, b" is here"], WARNING);
    let slot = &mut state.defines.as_mut_slice()[index];
    slot.free();
    *slot = def;
}

#[no_mangle]
pub unsafe extern "C" fn cf_preprocessor_remove_def(preprocessor: *mut CfPreprocessor, name: *const c_char) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let mut token = CfToken::END;
        token.text = StrRef {
            array: name,
            len: text(name).unwrap_or_default().len(),
        };
        (*preprocessor).remove_definition(&token);
    }
}
