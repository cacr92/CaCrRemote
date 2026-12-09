//! `gui/runtime/session_lifecycle.*`: callback gate for one peer session.
//!
//! Each callback holds a guard while it runs. Closing rejects new callbacks,
//! then waits for the running ones to finish.

use std::sync::{Condvar, Mutex};

#[derive(Default)]
struct GateState {
    accepting: bool,
    running: usize,
}

pub struct SessionCallbackGate {
    state: Mutex<GateState>,
    finished: Condvar,
}

impl Default for SessionCallbackGate {
    fn default() -> Self {
        Self {
            state: Mutex::new(GateState {
                accepting: true,
                running: 0,
            }),
            finished: Condvar::new(),
        }
    }
}

/// Decrements the count on drop, including early returns.
pub struct CallbackGuard<'a> {
    gate: &'a SessionCallbackGate,
    accepted: bool,
}

impl CallbackGuard<'_> {
    pub fn is_accepted(&self) -> bool {
        self.accepted
    }
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        if self.accepted {
            self.gate.end_callback();
        }
    }
}

impl SessionCallbackGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.accepting)
            .unwrap_or(false)
    }

    pub fn enter(&self) -> CallbackGuard<'_> {
        let accepted = self
            .state
            .lock()
            .map(|mut state| {
                if !state.accepting {
                    return false;
                }
                state.running += 1;
                true
            })
            .unwrap_or(false);
        CallbackGuard {
            gate: self,
            accepted,
        }
    }

    pub fn stop_accepting_if_idle(&self) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if !state.accepting || state.running != 0 {
            return false;
        }
        state.accepting = false;
        true
    }

    pub fn stop_accepting(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.accepting = false;
        }
    }

    /// Called by the session owner, never from within this session's callbacks.
    pub fn close(&self) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.accepting = false;
        // Waiting releases the lock so running callbacks can finish.
        while state.running != 0 {
            match self.finished.wait(state) {
                Ok(next) => state = next,
                Err(_) => return,
            }
        }
    }

    fn end_callback(&self) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.running = state.running.saturating_sub(1);
        if state.running == 0 {
            self.finished.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SessionCallbackGate;
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    #[test]
    fn guards_count_running_callbacks_until_dropped() {
        let gate = SessionCallbackGate::new();
        assert!(gate.is_active());
        {
            let guard = gate.enter();
            assert!(guard.is_accepted());
            assert!(!gate.stop_accepting_if_idle());
        }
        assert!(gate.stop_accepting_if_idle());
        assert!(!gate.is_active());
        assert!(!gate.enter().is_accepted());
        assert!(!gate.stop_accepting_if_idle());
    }

    #[test]
    fn close_waits_for_running_callbacks_and_rejects_new_ones() {
        let gate = Arc::new(SessionCallbackGate::new());
        let entered = Arc::new(Barrier::new(2));
        let worker = {
            let gate = Arc::clone(&gate);
            let entered = Arc::clone(&entered);
            std::thread::spawn(move || {
                let guard = gate.enter();
                assert!(guard.is_accepted());
                entered.wait();
                std::thread::sleep(Duration::from_millis(50));
            })
        };
        entered.wait();
        let closing = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || gate.close())
        };
        std::thread::sleep(Duration::from_millis(10));
        assert!(!gate.enter().is_accepted());
        worker.join().unwrap();
        closing.join().unwrap();
        assert!(!gate.is_active());
        assert!(!gate.enter().is_accepted());
        assert!(!gate.stop_accepting_if_idle());
    }

    #[test]
    fn stop_accepting_keeps_running_callbacks_valid() {
        let gate = SessionCallbackGate::new();
        let running = gate.enter();
        assert!(running.is_accepted());
        gate.stop_accepting();
        assert!(!gate.enter().is_accepted());
        drop(running);
        // Already stopped: nothing left to do on close.
        gate.close();
        assert!(!gate.is_active());
    }
}
