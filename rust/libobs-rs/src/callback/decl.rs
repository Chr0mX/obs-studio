//! Declarations of procedures and signals (`callback/decl.h`), such as
//! `void enable(ptr source, bool enabled)`.

use crate::bmem::bfree;
use crate::cf_lexer::CfKind;
use crate::cf_parser::{CfParser, Unexpected};
use crate::log::{log, shown, Level};
use crate::mem::{self, text, Array};
use std::ffi::{c_char, c_int};
use std::ptr;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub enum ParamType {
    Void,
    Int,
    Float,
    Bool,
    Ptr,
    String,
}

pub const IN: u32 = 1 << 0;
pub const OUT: u32 = 1 << 1;

struct Param {
    name: Vec<u8>,
    kind: ParamType,
    flags: u32,
}

pub struct Declaration {
    pub name: Vec<u8>,
    /// The last one is the return value, unless there is none.
    params: Vec<Param>,
}

fn param_type(name: &[u8]) -> Option<ParamType> {
    Some(match name {
        b"int" => ParamType::Int,
        b"float" => ParamType::Float,
        b"bool" => ParamType::Bool,
        b"ptr" => ParamType::Ptr,
        b"string" => ParamType::String,
        _ => return None,
    })
}

fn check_name(parser: &mut CfParser, name: &[u8]) {
    if param_type(name).is_some() || name == b"void" || name == b"return" {
        parser.error(&format!("'{}' is a reserved name", shown(name)));
    }
}

/// Reads the next name, or moves to the next comma.
fn next_name(parser: &mut CfParser, what: &str) -> Result<Vec<u8>, Unexpected> {
    let name = parser.next_name(what, Some(","))?;
    // SAFETY: the parser owns the text.
    Ok(unsafe { name.bytes() }.to_vec())
}

fn parse_param(parser: &mut CfParser, params: &mut Vec<Param>) -> Result<(), Unexpected> {
    const TYPE_OR_STORAGE: &str = "type or storage specifier";
    let mut flags = 0;
    let mut kind = next_name(parser, TYPE_OR_STORAGE)?;
    while let Some((flag, specifier)) = match kind.as_slice() {
        b"in" => Some((IN, "in")),
        b"out" => Some((OUT, "out")),
        _ => None,
    } {
        if flags & flag != 0 {
            parser.error(&format!("'{specifier}' specifier already exists"));
        }
        flags |= flag;
        kind = next_name(parser, TYPE_OR_STORAGE)?;
    }
    let Some(kind) = param_type(&kind) else {
        parser.expected("type");
        parser.go_to(&[",", ")"]);
        return Err(Unexpected::Continue);
    };

    let name = next_name(parser, "parameter name")?;
    if params.iter().any(|param| param.name == name) {
        parser.error(&format!("'{}' already exists", shown(&name)));
    }
    check_name(parser, &name);
    params.push(Param {
        name,
        kind,
        flags: if flags == 0 { IN } else { flags },
    });
    Ok(())
}

/// Reads parameters up to the closing bracket. If the text ends before that, the
/// declaration still counts: plugins may have such a mistake.
fn parse_params(parser: &mut CfParser) -> Vec<Param> {
    let mut params = Vec::new();
    // Stops at the end of the text
    let _ = (|| {
        while parser.peek()?.kind == CfKind::Name {
            match parse_param(parser, &mut params) {
                Ok(()) => parser.next_valid()?,
                Err(Unexpected::Continue) => {}
                Err(Unexpected::End) => return Err(Unexpected::End),
            }
            if parser.is(")") {
                break;
            }
            if parser.should_be(",", &[","]) == Err(Unexpected::End) {
                return Err(Unexpected::End);
            }
        }
        if !parser.is(")") {
            parser.next_should_be(")", &[])?;
        }
        Ok(())
    })();
    params
}

impl Declaration {
    /// Returns `None`, and logs why, if the text is not a declaration.
    pub fn parse(text: &[u8]) -> Option<Self> {
        let parsed = CfParser::run(text, b"declaration", |parser| {
            let return_type = match parser.name("return type", None) {
                // SAFETY: the parser owns the text.
                Ok(name) => match unsafe { name.bytes() } {
                    b"void" => Some(ParamType::Void),
                    name => param_type(name),
                },
                Err(_) => None,
            };
            if return_type.is_none() {
                parser.expected("return type");
            }

            let name = match parser.next_name("function name", Some("(")) {
                // SAFETY: the parser owns the text.
                Ok(name) => unsafe { name.bytes() }.to_vec(),
                Err(Unexpected::Continue) => Vec::new(),
                Err(Unexpected::End) => return None,
            };
            check_name(parser, &name);

            if parser.next_should_be("(", &["("]) == Err(Unexpected::End) {
                return None;
            }
            let mut params = parse_params(parser);
            if let Some(kind) = return_type.filter(|&kind| kind != ParamType::Void) {
                params.push(Param {
                    name: b"return".to_vec(),
                    kind,
                    flags: OUT,
                });
            }
            Some(Self { name, params })
        });
        if !parsed.messages.is_empty() {
            log(
                Level::Warning,
                [b"Errors/warnings for '", text, b"':\n\n", &parsed.messages].concat(),
            );
        }
        parsed.result.flatten()
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DeclParam {
    name: *mut c_char,
    kind: c_int,
    flags: u32,
}

#[repr(C)]
pub struct DeclInfo {
    name: *mut c_char,
    decl_string: *const c_char,
    params: Array<DeclParam>,
}

#[no_mangle]
pub unsafe extern "C" fn parse_decl_string(decl: *mut DeclInfo, decl_string: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    let (decl, declaration) = unsafe { (&mut *decl, Declaration::parse(text(decl_string).unwrap_or_default())) };
    let Some(declaration) = declaration else {
        // Releases what was in it, as in C
        for param in decl.params.as_slice() {
            // SAFETY: the names belong to the declaration.
            unsafe { bfree(param.name.cast()) };
        }
        decl.params.free();
        // SAFETY: as above.
        unsafe { bfree(decl.name.cast()) };
        decl.name = ptr::null_mut();
        decl.decl_string = ptr::null();
        return false;
    };
    decl.decl_string = decl_string;
    decl.name = mem::string(&declaration.name);
    for param in declaration.params {
        decl.params.push(DeclParam {
            name: mem::string(&param.name),
            kind: param.kind as c_int,
            flags: param.flags,
        });
    }
    true
}
