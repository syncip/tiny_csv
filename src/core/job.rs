//! Fortschritt und Abbruch für Hintergrundaufgaben.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, mpsc};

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

/// Ein Hintergrundthread mit genau einem Ergebnis. Beim Verwerfen wird abgebrochen.
pub struct Job<T> {
    pub label: String,
    pub progress: Arc<Progress>,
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
        Self { label: label.into(), progress, rx }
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
