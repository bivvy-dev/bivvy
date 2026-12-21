//! Host lookups that run on their own thread, so the download that waits for
//! one keeps its timeout running.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

pub(super) type LookupError = Box<dyn std::error::Error + Send + Sync>;

type LookupOutcome<T> = Result<T, LookupError>;

/// The outcome of a lookup running on its own thread, ready once the thread finishes.
pub(super) struct BackgroundLookup<T> {
    slot: Arc<Mutex<LookupSlot<T>>>,
}

struct LookupSlot<T> {
    outcome: Option<LookupOutcome<T>>,
    waiting_task: Option<Waker>,
}

/// Start `lookup` on a new thread and return its outcome as a future.
pub(super) fn run_in_background<T, F>(lookup: F) -> BackgroundLookup<T>
where
    T: Send + 'static,
    F: FnOnce() -> LookupOutcome<T> + Send + 'static,
{
    let slot = Arc::new(Mutex::new(LookupSlot {
        outcome: None,
        waiting_task: None,
    }));
    let thread_slot = Arc::clone(&slot);
    let started = std::thread::Builder::new()
        .name("bivvy-host-lookup".to_string())
        .spawn(move || deliver(&thread_slot, lookup()));
    if let Err(error) = started {
        deliver(&slot, Err(Box::new(error)));
    }
    BackgroundLookup { slot }
}

fn deliver<T>(slot: &Mutex<LookupSlot<T>>, outcome: LookupOutcome<T>) {
    let waiting_task = {
        let mut slot = lock(slot);
        slot.outcome = Some(outcome);
        slot.waiting_task.take()
    };
    if let Some(task) = waiting_task {
        task.wake();
    }
}

fn lock<T>(slot: &Mutex<LookupSlot<T>>) -> MutexGuard<'_, LookupSlot<T>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<T> Future for BackgroundLookup<T> {
    type Output = LookupOutcome<T>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = lock(&self.slot);
        match slot.outcome.take() {
            Some(outcome) => Poll::Ready(outcome),
            None => {
                slot.waiting_task = Some(context.waker().clone());
                Poll::Pending
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::task::Wake;

    struct UnparkOnWake(std::thread::Thread);

    impl Wake for UnparkOnWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    fn current_thread_waker() -> Waker {
        Waker::from(Arc::new(UnparkOnWake(std::thread::current())))
    }

    fn wait_for<T>(mut lookup: BackgroundLookup<T>) -> LookupOutcome<T> {
        let waker = current_thread_waker();
        let mut context = Context::from_waker(&waker);
        loop {
            if let Poll::Ready(outcome) = Pin::new(&mut lookup).poll(&mut context) {
                return outcome;
            }
            std::thread::park();
        }
    }

    #[test]
    fn the_lookup_outcome_is_returned_once_the_thread_finishes() {
        let outcome = wait_for(run_in_background(|| Ok(vec![7_u16])));

        assert_eq!(outcome.unwrap(), vec![7]);
    }

    #[test]
    fn a_failed_lookup_returns_its_error() {
        let outcome: LookupOutcome<u16> = wait_for(run_in_background(|| {
            Err("no such host: fake.invalid".into())
        }));

        assert_eq!(
            outcome.unwrap_err().to_string(),
            "no such host: fake.invalid"
        );
    }

    #[test]
    fn the_lookup_is_pending_until_the_thread_finishes() {
        let (release, released) = mpsc::channel::<()>();
        let mut lookup = run_in_background(move || {
            released.recv()?;
            Ok("resolved")
        });
        let waker = current_thread_waker();
        let mut context = Context::from_waker(&waker);

        assert!(Pin::new(&mut lookup).poll(&mut context).is_pending());

        release.send(()).unwrap();
        assert_eq!(wait_for(lookup).unwrap(), "resolved");
    }
}
