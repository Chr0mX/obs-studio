//! Runs tasks one after another on a separate thread (`util/task.h`).

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

type Function = unsafe extern "C" fn(*mut c_void);

struct Task {
    function: Function,
    param: *mut c_void,
}

// SAFETY: the pointer is only passed on. Whoever queued it expects another thread.
unsafe impl Send for Task {}

#[derive(Default)]
struct State {
    tasks: VecDeque<Task>,
    /// Tasks taken from the queue so far
    started: u64,
    /// How many times the queue was found empty while someone waited
    drained: u64,
    waiting: usize,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    work: Condvar,
    drained: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs tasks until the queue is empty and told to stop.
    fn run(&self) {
        let mut state = self.lock();
        loop {
            if let Some(task) = state.tasks.pop_front() {
                state.started += 1;
                drop(state);
                // SAFETY: whoever queued the task guarantees its parameter.
                unsafe { (task.function)(task.param) };
                state = self.lock();
                continue;
            }
            if state.waiting != 0 {
                state.waiting = 0;
                state.drained += 1;
                self.drained.notify_all();
            }
            if state.stop {
                return;
            }
            state = self.work.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

pub struct TaskQueue {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

/// # Safety
/// `queue` must be null or a queue that has not been destroyed.
unsafe fn get<'a>(queue: *const TaskQueue) -> Option<&'a TaskQueue> {
    // SAFETY: guaranteed by the caller.
    unsafe { queue.as_ref() }
}

#[no_mangle]
pub extern "C" fn os_task_queue_create() -> *mut TaskQueue {
    let shared = Arc::<Shared>::default();
    let thread = thread::Builder::new().name("tiny_tubular_task_thread".into()).spawn({
        let shared = Arc::clone(&shared);
        move || shared.run()
    });
    match thread {
        Ok(thread) => Box::into_raw(Box::new(TaskQueue { shared, thread })),
        Err(_) => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn os_task_queue_queue_task(
    queue: *mut TaskQueue,
    function: Option<Function>,
    param: *mut c_void,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let Some((queue, function)) = unsafe { get(queue) }.zip(function) else {
        return false;
    };
    queue.shared.lock().tasks.push_back(Task { function, param });
    queue.shared.work.notify_one();
    true
}

/// Runs all remaining tasks first.
#[no_mangle]
pub unsafe extern "C" fn os_task_queue_destroy(queue: *mut TaskQueue) {
    if queue.is_null() {
        return;
    }
    // SAFETY: it came from `os_task_queue_create`.
    let queue = unsafe { Box::from_raw(queue) };
    queue.shared.lock().stop = true;
    queue.shared.work.notify_one();
    // The thread does not panic.
    let _ = queue.thread.join();
}

/// Waits until the queue is empty. Returns whether that took any tasks.
#[no_mangle]
pub unsafe extern "C" fn os_task_queue_wait(queue: *mut TaskQueue) -> bool {
    // SAFETY: guaranteed by the caller.
    let Some(queue) = (unsafe { get(queue) }) else {
        return false;
    };
    let mut state = queue.shared.lock();
    let (started, drained) = (state.started, state.drained);
    state.waiting += 1;
    queue.shared.work.notify_one();
    while state.drained == drained {
        state = queue.shared.drained.wait(state).unwrap_or_else(PoisonError::into_inner);
    }
    state.started != started
}

/// Whether this is called from a task of the queue.
#[no_mangle]
pub unsafe extern "C" fn os_task_queue_inside(queue: *mut TaskQueue) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe { get(queue) }.is_some_and(|queue| queue.thread.thread().id() == thread::current().id())
}
