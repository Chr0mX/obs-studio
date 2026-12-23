//! Signals that plugins and scripts can connect to (`callback/signal.h`).
//!
//! A signal holds its lock while it calls its callbacks. Once a callback is disconnected,
//! it is therefore not running on any other thread. Callbacks may connect, disconnect and
//! signal again.

use super::calldata::CallData;
use super::decl::Declaration;
use crate::log::{log, shown, Level};
use crate::mem::text;
use crate::sync::Reentrant;
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void};
use std::iter;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

type SignalFunction = unsafe extern "C" fn(*mut c_void, *mut CallData);
type GlobalFunction = unsafe extern "C" fn(*mut c_void, *const c_char, *mut CallData);

#[derive(Clone, Copy)]
struct Callback<F> {
    function: F,
    data: *mut c_void,
    /// Keeps the handler alive while connected
    keeps_handler: bool,
    /// Disconnected while the list was in use. It is not called any more.
    removed: bool,
}

/// Callbacks in the order they were connected.
struct Callbacks<F> {
    list: RefCell<Vec<Callback<F>>>,
    /// How many times the list is being gone through, one inside the other. Until none
    /// is left, callbacks keep their position.
    active: Cell<usize>,
}

// SAFETY: the pointers are only passed on. Whoever connected them is responsible for threads.
unsafe impl<F> Send for Callbacks<F> {}

impl<F> Default for Callbacks<F> {
    fn default() -> Self {
        Self {
            list: RefCell::default(),
            active: Cell::new(0),
        }
    }
}

/// The callback that is running on this thread.
#[derive(Clone, Copy)]
struct Current {
    callbacks: *const c_void,
    index: usize,
    remove: unsafe fn(*const c_void, usize),
}

thread_local!(static CURRENT: Cell<Option<Current>> = const { Cell::new(None) });

impl<F: Copy + PartialEq> Callbacks<F> {
    fn position(&self, function: F, data: *mut c_void, include_removed: bool) -> Option<usize> {
        self.list.borrow().iter().position(|callback| {
            callback.function == function && callback.data == data && (include_removed || !callback.removed)
        })
    }

    fn add(&self, function: F, data: *mut c_void, keeps_handler: bool) {
        self.list.borrow_mut().push(Callback {
            function,
            data,
            keeps_handler,
            removed: false,
        });
    }

    /// Removes a callback, now or once the list is no longer in use. Returns whether its
    /// hold on the handler is to be released now.
    fn remove(&self, index: usize) -> bool {
        let mut list = self.list.borrow_mut();
        if self.active.get() != 0 {
            list[index].removed = true;
            return false;
        }
        list.remove(index).keeps_handler
    }

    /// Calls every callback, including those that are added meanwhile. Returns how many
    /// holds on the handler are to be released.
    fn call(&self, call: impl Fn(F, *mut c_void)) -> usize {
        /// # Safety
        /// `callbacks` must be a list that is in use on this thread.
        unsafe fn remove<F: Copy + PartialEq>(callbacks: *const c_void, index: usize) {
            // SAFETY: guaranteed by the caller.
            unsafe { &*callbacks.cast::<Callbacks<F>>() }.remove(index);
        }

        self.active.set(self.active.get() + 1);
        for index in 0.. {
            let Some(callback) = self.list.borrow().get(index).copied() else {
                break;
            };
            if !callback.removed {
                let previous = CURRENT.replace(Some(Current {
                    callbacks: std::ptr::from_ref(self).cast(),
                    index,
                    remove: remove::<F>,
                }));
                call(callback.function, callback.data);
                CURRENT.set(previous);
            }
        }
        self.active.set(self.active.get() - 1);

        let mut released = 0;
        if self.active.get() == 0 {
            self.list.borrow_mut().retain(|callback| {
                released += usize::from(callback.removed && callback.keeps_handler);
                !callback.removed
            });
        }
        released
    }
}

struct Signal {
    name: Vec<u8>,
    callbacks: Reentrant<Callbacks<SignalFunction>>,
    /// Signals are only ever added, so looking one up takes no lock.
    next: OnceLock<Box<Signal>>,
}

pub struct SignalHandler {
    first: OnceLock<Box<Signal>>,
    holds: AtomicUsize,
    global: Reentrant<Callbacks<GlobalFunction>>,
}

impl SignalHandler {
    fn find(&self, name: &[u8]) -> Option<&Signal> {
        iter::successors(self.first.get(), |signal| signal.next.get())
            .find(|signal| signal.name == name)
            .map(Box::as_ref)
    }

    /// Returns false if the name is taken.
    fn add(&self, name: Vec<u8>) -> bool {
        let mut signal = Box::new(Signal {
            name,
            callbacks: Reentrant::default(),
            next: OnceLock::new(),
        });
        let mut slot = &self.first;
        loop {
            // Fails if there is a signal in this place, perhaps since a moment ago
            match slot.set(signal) {
                Ok(()) => return true,
                Err(rejected) => signal = rejected,
            }
            match slot.get() {
                Some(existing) if existing.name != signal.name => slot = &existing.next,
                _ => return false,
            }
        }
    }
}

impl Drop for SignalHandler {
    fn drop(&mut self) {
        // One at a time, instead of each signal dropping the next
        let mut next = self.first.take();
        while let Some(mut signal) = next {
            next = signal.next.take();
        }
    }
}

/// # Safety
/// `handler` must be valid, and not be used after its last hold is released.
unsafe fn release(handler: *mut SignalHandler) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        if (*handler).holds.fetch_sub(1, Ordering::AcqRel) == 1 {
            drop(Box::from_raw(handler));
        }
    }
}

#[no_mangle]
pub extern "C" fn signal_handler_create() -> *mut SignalHandler {
    Box::into_raw(Box::new(SignalHandler {
        first: OnceLock::new(),
        holds: AtomicUsize::new(1),
        global: Reentrant::default(),
    }))
}

/// The handler goes away once all callbacks that keep it are disconnected.
#[no_mangle]
pub unsafe extern "C" fn signal_handler_destroy(handler: *mut SignalHandler) {
    if !handler.is_null() {
        // SAFETY: guaranteed by the caller.
        unsafe { release(handler) }
    }
}

#[no_mangle]
pub unsafe extern "C" fn signal_handler_add(handler: *mut SignalHandler, signal_decl: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    let (handler, signal_decl) = unsafe { (handler.as_ref(), text(signal_decl).unwrap_or_default()) };
    let Some(handler) = handler else {
        return false;
    };
    let Some(Declaration { name, .. }) = Declaration::parse(signal_decl) else {
        let signal_decl = shown(signal_decl);
        log(Level::Error, format!("Signal declaration invalid: {signal_decl}"));
        return false;
    };
    let message = format!("Signal declaration '{}' exists", shown(&name));
    let added = handler.add(name);
    if !added {
        log(Level::Warning, message);
    }
    added
}

/// # Safety
/// `handler` must be null or valid, and `signal` null or terminated.
unsafe fn connect(
    handler: *mut SignalHandler,
    signal: *const c_char,
    function: Option<SignalFunction>,
    data: *mut c_void,
    keeps_handler: bool,
) {
    // SAFETY: guaranteed by the caller.
    let (handler, name) = unsafe { (handler.as_ref(), text(signal).unwrap_or_default()) };
    let (Some(handler), Some(function)) = (handler, function) else {
        return;
    };
    let Some(signal) = handler.find(name) else {
        log(
            Level::Warning,
            format!("signal_handler_connect: signal '{}' not found", shown(name)),
        );
        return;
    };
    signal.callbacks.with(|callbacks| {
        if keeps_handler {
            handler.holds.fetch_add(1, Ordering::Relaxed);
        }
        if keeps_handler || callbacks.position(function, data, true).is_none() {
            callbacks.add(function, data, keeps_handler);
        }
    });
}

#[no_mangle]
pub unsafe extern "C" fn signal_handler_connect(
    handler: *mut SignalHandler,
    signal: *const c_char,
    function: Option<SignalFunction>,
    data: *mut c_void,
) {
    // SAFETY: guaranteed by the caller.
    unsafe { connect(handler, signal, function, data, false) }
}

#[no_mangle]
pub unsafe extern "C" fn signal_handler_connect_ref(
    handler: *mut SignalHandler,
    signal: *const c_char,
    function: Option<SignalFunction>,
    data: *mut c_void,
) {
    // SAFETY: guaranteed by the caller.
    unsafe { connect(handler, signal, function, data, true) }
}

#[no_mangle]
pub unsafe extern "C" fn signal_handler_disconnect(
    handler: *mut SignalHandler,
    signal: *const c_char,
    function: Option<SignalFunction>,
    data: *mut c_void,
) {
    // SAFETY: guaranteed by the caller.
    let signal = unsafe { handler.as_ref().zip(text(signal)) }.and_then(|(handler, name)| handler.find(name));
    let (Some(signal), Some(function)) = (signal, function) else {
        return;
    };
    let keeps_handler = signal.callbacks.with(|callbacks| {
        callbacks
            .position(function, data, false)
            .is_some_and(|index| callbacks.remove(index))
    });
    if keeps_handler {
        // SAFETY: this is the hold of the callback, and nothing is used afterwards.
        unsafe { release(handler) }
    }
}

/// Disconnects the callback that calls this.
#[no_mangle]
pub extern "C" fn signal_handler_remove_current() {
    if let Some(current) = CURRENT.get() {
        // SAFETY: the list is in use while its callback runs.
        unsafe { (current.remove)(current.callbacks, current.index) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn signal_handler_signal(
    handler: *mut SignalHandler,
    signal: *const c_char,
    params: *mut CallData,
) {
    // SAFETY: guaranteed by the caller.
    let Some((handler, name)) = (unsafe { handler.as_ref().zip(text(signal)) }) else {
        return;
    };
    let Some(found) = handler.find(name) else {
        return;
    };
    let released = found.callbacks.with(|callbacks| {
        // SAFETY: whoever connected the callback guarantees its data.
        callbacks.call(|function, data| unsafe { function(data, params) })
    });
    handler.global.with(|callbacks| {
        // SAFETY: as above.
        callbacks.call(|function, data| unsafe { function(data, signal, params) })
    });
    // The caller still uses the handler, so this never destroys it.
    handler.holds.fetch_sub(released, Ordering::AcqRel);
}

/// The callback is called for every signal.
#[no_mangle]
pub unsafe extern "C" fn signal_handler_connect_global(
    handler: *mut SignalHandler,
    function: Option<GlobalFunction>,
    data: *mut c_void,
) {
    // SAFETY: guaranteed by the caller.
    if let Some((handler, function)) = unsafe { handler.as_ref() }.zip(function) {
        handler.global.with(|callbacks| {
            if callbacks.position(function, data, false).is_none() {
                callbacks.add(function, data, false);
            }
        });
    }
}

#[no_mangle]
pub unsafe extern "C" fn signal_handler_disconnect_global(
    handler: *mut SignalHandler,
    function: Option<GlobalFunction>,
    data: *mut c_void,
) {
    // SAFETY: guaranteed by the caller.
    if let Some((handler, function)) = unsafe { handler.as_ref() }.zip(function) {
        handler.global.with(|callbacks| {
            if let Some(index) = callbacks.position(function, data, false) {
                callbacks.remove(index);
            }
        });
    }
}
