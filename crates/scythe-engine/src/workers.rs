//! Threads that help the calling thread run one job, for the tracks of a dependency level.
//!
//! A rayon pool fit poorly: the caller sat blocked on a condition variable while the pool
//! rendered, and each idle worker went through dozens of rounds of stealing and `sched_yield`
//! before it slept, every level of every block, which burnt cores without making a render any
//! faster. Here the caller runs the job too, and a thread with nothing to do spins only for a
//! few microseconds before it parks.

use std::any::Any;
use std::cell::UnsafeCell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::thread::{JoinHandle, Thread};

/// How often a waiting thread checks before it parks. Spinning for longer, up to 100 us to catch
/// the next level after the routing between two, bought neither render time nor shorter
/// 64-frame blocks, only CPU time.
const SPINS: u32 = 64;

type Job<'a> = &'a (dyn Fn() + Sync + 'a);

struct Shared {
    /// The job of the current call: a reference on the caller's stack.
    job: AtomicPtr<Job<'static>>,
    /// The thread that runs the current call, for the last helper to wake it.
    caller: UnsafeCell<Option<Thread>>,
    /// Bumped for each call; helpers wait for it to change.
    epoch: AtomicU64,
    /// Helpers that may still join the current call.
    tickets: AtomicUsize,
    /// Helpers of the current call that have finished the job.
    done: AtomicUsize,
    caller_parked: AtomicBool,
    parked: Box<[AtomicBool]>,
    /// Held by the thread whose call the helpers serve.
    busy: AtomicBool,
    stop: AtomicBool,
    panic: std::sync::Mutex<Option<Box<dyn Any + Send>>>,
}

// SAFETY: `caller` is written by the thread holding `busy` before it hands out tickets, and read
// by a helper holding a ticket, which the writer waits for before it lets `busy` go.
unsafe impl Sync for Shared {}

pub struct Workers {
    shared: Arc<Shared>,
    helpers: Vec<Thread>,
    handles: Vec<JoinHandle<()>>,
}

impl Workers {
    /// `threads` in all, counting the caller: `threads - 1` helpers named `name-{i}`, each
    /// running `start` first.
    pub fn new(threads: usize, name: &str, start: fn()) -> Self {
        let helpers = threads.saturating_sub(1);
        let shared = Arc::new(Shared {
            job: AtomicPtr::new(std::ptr::null_mut()),
            caller: UnsafeCell::new(None),
            epoch: AtomicU64::new(0),
            tickets: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
            caller_parked: AtomicBool::new(false),
            parked: (0..helpers).map(|_| AtomicBool::new(false)).collect(),
            busy: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            panic: std::sync::Mutex::new(None),
        });
        let handles: Vec<JoinHandle<()>> = (0..helpers)
            .map(|i| {
                let s = shared.clone();
                std::thread::Builder::new()
                    .name(format!("{name}-{i}"))
                    .spawn(move || {
                        start();
                        help(&s, i);
                    })
                    .expect("spawn track render threads")
            })
            .collect();
        let helpers = handles.iter().map(|h| h.thread().clone()).collect();
        Self { shared, helpers, handles }
    }

    /// The threads a call can run on, the caller's included.
    pub fn threads(&self) -> usize {
        self.helpers.len() + 1
    }

    /// Runs `job` on this thread and on up to `extra` helpers at once, returning once every
    /// run has returned. With the helpers serving another thread's call, this thread runs
    /// `job` alone.
    pub fn run(&self, extra: usize, job: &(dyn Fn() + Sync)) {
        let s = &*self.shared;
        let extra = extra.min(self.helpers.len());
        if extra == 0 || s.busy.swap(true, Ordering::Acquire) {
            job();
            return;
        }
        let me = std::thread::current();
        // SAFETY: this thread holds `busy` and no ticket is out, so no helper reads `caller`.
        let caller = unsafe { &mut *s.caller.get() };
        if caller.as_ref().map(Thread::id) != Some(me.id()) {
            *caller = Some(me);
        }
        // SAFETY: the helpers reach the job only while holding a ticket, and this call waits
        // for every ticket handed out before it returns, so the borrow outlives their use.
        let job: Job<'static> = unsafe { std::mem::transmute::<Job<'_>, Job<'static>>(job) };
        s.job.store(&job as *const Job<'static> as *mut Job<'static>, Ordering::Relaxed);
        s.done.store(0, Ordering::Relaxed);
        s.tickets.store(extra, Ordering::Release);
        s.epoch.fetch_add(1, Ordering::SeqCst);
        let spinning = s.parked.iter().filter(|p| !p.load(Ordering::SeqCst)).count();
        let mut wake = extra.saturating_sub(spinning);
        for (p, t) in s.parked.iter().zip(&self.helpers) {
            if wake == 0 {
                break;
            }
            if p.load(Ordering::SeqCst) {
                t.unpark();
                wake -= 1;
            }
        }
        let mine = catch_unwind(AssertUnwindSafe(job));
        let claimed = extra - s.tickets.swap(0, Ordering::AcqRel);
        let mut spins = 0;
        while s.done.load(Ordering::Acquire) != claimed {
            spins += 1;
            if spins > SPINS {
                s.caller_parked.store(true, Ordering::SeqCst);
                while s.done.load(Ordering::SeqCst) != claimed {
                    std::thread::park();
                }
                s.caller_parked.store(false, Ordering::Relaxed);
                break;
            }
            std::hint::spin_loop();
        }
        let theirs = s.panic.try_lock().ok().and_then(|mut p| p.take());
        s.busy.store(false, Ordering::Release);
        if let Err(e) = mine {
            resume_unwind(e);
        }
        if let Some(e) = theirs {
            resume_unwind(e);
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
        for t in &self.helpers {
            t.unpark();
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

fn help(s: &Shared, me: usize) {
    let mut seen = 0;
    loop {
        let mut spins = 0;
        loop {
            let epoch = s.epoch.load(Ordering::Acquire);
            if epoch != seen {
                seen = epoch;
                break;
            }
            spins += 1;
            if spins > SPINS {
                s.parked[me].store(true, Ordering::SeqCst);
                while s.epoch.load(Ordering::SeqCst) == seen {
                    std::thread::park();
                }
                s.parked[me].store(false, Ordering::SeqCst);
                continue;
            }
            std::hint::spin_loop();
        }
        if s.stop.load(Ordering::Acquire) {
            return;
        }
        let mut t = s.tickets.load(Ordering::Relaxed);
        while t > 0 {
            match s.tickets.compare_exchange_weak(t, t - 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => break,
                Err(now) => t = now,
            }
        }
        if t == 0 {
            continue;
        }
        // SAFETY: with a ticket held, the caller waits for this helper, so the job and the
        // caller's handle stay as it published them.
        let (job, caller) = unsafe { (*s.job.load(Ordering::Relaxed), (*s.caller.get()).clone()) };
        if let Err(e) = catch_unwind(AssertUnwindSafe(job))
            && let Ok(mut p) = s.panic.lock()
        {
            *p = Some(e);
        }
        s.done.fetch_add(1, Ordering::SeqCst);
        if s.caller_parked.load(Ordering::SeqCst)
            && let Some(c) = caller
        {
            c.unpark();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn every_helper_asked_for_runs_the_job_and_the_caller_waits_for_them() {
        let w = Workers::new(4, "test-workers", || {});
        for round in 0..2000 {
            let ran = AtomicUsize::new(0);
            let extra = round % 4;
            w.run(extra, &|| {
                if round % 100 == 0 {
                    std::thread::sleep(Duration::from_micros(200));
                }
                ran.fetch_add(1, Ordering::Relaxed);
            });
            let ran = ran.load(Ordering::Relaxed);
            assert!((1..=extra + 1).contains(&ran), "round {round}: {ran} runs for {extra} helpers");
        }
    }

    #[test]
    fn a_call_shares_work_out_through_the_job() {
        let w = Workers::new(3, "test-workers", || {});
        let next = AtomicUsize::new(0);
        let sum = AtomicU64::new(0);
        w.run(2, &|| {
            while let Some(i) = Some(next.fetch_add(1, Ordering::Relaxed)).filter(|&i| i < 1000) {
                sum.fetch_add(i as u64, Ordering::Relaxed);
            }
        });
        assert_eq!(sum.load(Ordering::Relaxed), 999 * 1000 / 2);
    }

    #[test]
    fn concurrent_callers_each_finish_their_job() {
        let w = Workers::new(3, "test-workers", || {});
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..500 {
                        let next = AtomicUsize::new(0);
                        w.run(2, &|| while next.fetch_add(1, Ordering::Relaxed) < 50 {});
                        assert!(next.load(Ordering::Relaxed) >= 50);
                    }
                });
            }
        });
    }

    #[test]
    fn a_panic_on_a_helper_reaches_the_caller() {
        let w = Workers::new(2, "test-workers", || {});
        let first = AtomicBool::new(true);
        let r = catch_unwind(AssertUnwindSafe(|| {
            w.run(1, &|| {
                if !first.swap(false, Ordering::SeqCst) {
                    panic!("track");
                }
                std::thread::sleep(Duration::from_millis(20));
            })
        }));
        assert!(r.is_err());
        let ran = AtomicUsize::new(0);
        w.run(1, &|| {
            ran.fetch_add(1, Ordering::Relaxed);
        });
        assert!(ran.load(Ordering::Relaxed) >= 1);
    }
}
