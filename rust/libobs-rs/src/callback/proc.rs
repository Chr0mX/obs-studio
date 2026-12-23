//! Procedures that plugins and scripts can call by name (`callback/proc.h`).

use super::calldata::CallData;
use super::decl::Declaration;
use crate::log::{log, shown, Level};
use crate::mem::text;
use std::ffi::{c_char, c_void};
use std::sync::{Mutex, PoisonError};

type Function = unsafe extern "C" fn(*mut c_void, *mut CallData);

struct Procedure {
    name: Vec<u8>,
    function: Function,
    data: *mut c_void,
}

// SAFETY: the pointer is only passed on. Whoever added it is responsible for threads.
unsafe impl Send for Procedure {}

#[derive(Default)]
pub struct ProcHandler {
    procedures: Mutex<Vec<Procedure>>,
}

#[no_mangle]
pub extern "C" fn proc_handler_create() -> *mut ProcHandler {
    Box::into_raw(Box::default())
}

#[no_mangle]
pub unsafe extern "C" fn proc_handler_destroy(handler: *mut ProcHandler) {
    if !handler.is_null() {
        // SAFETY: it came from `proc_handler_create`.
        drop(unsafe { Box::from_raw(handler) });
    }
}

#[no_mangle]
pub unsafe extern "C" fn proc_handler_add(
    handler: *mut ProcHandler,
    decl_string: *const c_char,
    function: Option<Function>,
    data: *mut c_void,
) {
    // SAFETY: guaranteed by the caller.
    let (handler, decl_string) = unsafe { (handler.as_ref(), text(decl_string).unwrap_or_default()) };
    let (Some(handler), Some(function)) = (handler, function) else {
        return;
    };
    let Some(Declaration { name, .. }) = Declaration::parse(decl_string) else {
        let decl_string = shown(decl_string);
        log(Level::Error, format!("Function declaration invalid: {decl_string}"));
        return;
    };
    let mut procedures = handler.procedures.lock().unwrap_or_else(PoisonError::into_inner);
    if procedures.iter().any(|procedure| procedure.name == name) {
        drop(procedures);
        log(Level::Warning, format!("Procedure '{}' already exists", shown(&name)));
    } else {
        procedures.push(Procedure { name, function, data });
    }
}

/// Returns false if there is no such procedure.
#[no_mangle]
pub unsafe extern "C" fn proc_handler_call(
    handler: *mut ProcHandler,
    name: *const c_char,
    params: *mut CallData,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let Some((handler, name)) = (unsafe { handler.as_ref().zip(text(name)) }) else {
        return false;
    };
    // The lock is not held during the call.
    let found = handler
        .procedures
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|procedure| procedure.name == name)
        .map(|procedure| (procedure.function, procedure.data));
    if let Some((function, data)) = found {
        // SAFETY: whoever added the procedure guarantees the data.
        unsafe { function(data, params) };
    }
    found.is_some()
}
