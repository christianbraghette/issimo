use core::{
    cell::RefCell,
    fmt, future,
    sync::atomic::{AtomicBool, Ordering},
    task::{Poll, Waker},
};

use critical_section::Mutex;

/// Pauses and resumes running Lua code from the outside.
///
/// This can be used from anywhere, including interrupt handlers and other threads, so it is normally
/// stored in a `static`. It is used by [`Lua::execute_async`](crate::Lua::execute_async), or by a
/// [`Fuel`](crate::Fuel) created with [`Fuel::with_interrupt`](crate::Fuel::with_interrupt).
///
/// Lua code is always paused in between of two VM instructions, at most 64 instructions after calling
/// [`Interrupt::pause`]. A Rust callback that is running has to return first.
pub struct Interrupt {
    paused: AtomicBool,
    waker: Mutex<RefCell<Option<Waker>>>,
}

impl Default for Interrupt {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Interrupt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interrupt")
            .field("paused", &self.is_paused())
            .finish()
    }
}

impl Interrupt {
    pub const fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            waker: Mutex::new(RefCell::new(None)),
        }
    }

    /// Stop running Lua code as soon as possible. This does not wait until it has stopped.
    pub fn pause(&self) {
        self.paused.store(true, Ordering::Release);
    }

    /// Continue from the exact point where the Lua code has been paused.
    pub fn resume(&self) {
        // `Interrupt::resumed` checks this while holding the same lock, so it can't miss the wakeup.
        let waker = critical_section::with(|cs| {
            self.paused.store(false, Ordering::Release);
            self.waker.borrow_ref_mut(cs).take()
        });
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Wait until this is not paused. Returns immediately if it already isn't.
    ///
    /// Only one task at a time should wait for the same `Interrupt`. More than one will work, but they
    /// will continuously wake each other.
    pub async fn resumed(&self) {
        future::poll_fn(|cx| {
            if !self.is_paused() {
                return Poll::Ready(());
            }
            let waker = cx.waker().clone();
            let (poll, old) = critical_section::with(|cs| {
                if self.is_paused() {
                    (Poll::Pending, self.waker.borrow_ref_mut(cs).replace(waker))
                } else {
                    (Poll::Ready(()), None)
                }
            });
            if let Some(old) = old {
                if !old.will_wake(cx.waker()) {
                    old.wake();
                }
            }
            poll
        })
        .await
    }
}
