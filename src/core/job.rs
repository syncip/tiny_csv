//! Fortschritt und Abbruch für Hintergrundaufgaben.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Instant;

#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    cancel: AtomicBool,
}

impl Progress {
    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Relaxed);
    }
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Relaxed);
        if t == 0 { 0.0 } else { (self.done.load(Relaxed) as f64 / t as f64).min(1.0) as f32 }
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
}

/// Rechnet auf eigenen Threads mit niedriger Priorität. Lange Durchläufe belegen sonst alle gemeinsamen
/// Rechenthreads, und die Ansicht käme erst danach wieder an die Reihe.
pub fn heavy<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    match POOL.get_or_init(|| rayon::ThreadPoolBuilder::new().start_handler(|_| lower_priority()).build().ok()) {
        Some(p) => p.install(f),
        None => f(),
    }
}

#[cfg(windows)]
fn lower_priority() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
    }
    // SAFETY: Der Pseudo-Handle des eigenen Threads ist immer gültig; -1 heißt „niedriger als normal“.
    unsafe { SetThreadPriority(GetCurrentThread(), -1) };
}

#[cfg(not(windows))]
fn lower_priority() {}

/// Ein Hintergrundthread mit genau einem Ergebnis. Beim Verwerfen wird abgebrochen.
pub struct Job<T> {
    pub label: String,
    pub progress: Arc<Progress>,
    pub started: Instant,
    rx: mpsc::Receiver<T>,
}

pub enum Poll<T> {
    Pending,
    Ready(T),
    Failed,
}

impl<T: Send + 'static> Job<T> {
    pub fn spawn(label: impl Into<String>, f: impl FnOnce(&Progress) -> T + Send + 'static) -> Self {
        let progress = Arc::new(Progress::default());
        let (tx, rx) = mpsc::channel();
        let p = progress.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f(&p));
        });
        Self { label: label.into(), progress, started: Instant::now(), rx }
    }

    pub fn poll(&self) -> Poll<T> {
        match self.rx.try_recv() {
            Ok(v) => Poll::Ready(v),
            Err(mpsc::TryRecvError::Empty) => Poll::Pending,
            Err(mpsc::TryRecvError::Disconnected) => Poll::Failed,
        }
    }

    pub fn wait(self) -> Option<T> {
        self.rx.recv().ok()
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.progress.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rayon::prelude::*;

    /// Ein langer Durchlauf darf die Rechnungen für die Ansicht nicht aufhalten.
    #[test]
    fn lange_rechnung_haelt_die_ansicht_nicht_auf() {
        let j = Job::spawn("lang", |p| {
            heavy(|| {
                (0..100_000).into_par_iter().for_each(|_| {
                    p.add(1);
                    if !p.cancelled() {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                })
            })
        });
        while j.progress.done.load(Relaxed) == 0 {
            std::thread::yield_now();
        }
        assert_eq!((0..1000u64).into_par_iter().sum::<u64>(), 499_500);
        assert!(matches!(j.poll(), Poll::Pending), "die Ansicht war zuerst fertig");
    }
}
