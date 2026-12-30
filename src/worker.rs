//! Background thread for reads that make the hardware or the kernel work for tens of milliseconds:
//! drive temperatures, fans, NVML, page tables. The screen never waits for them.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

type Job = Box<dyn FnOnce() + Send>;

/// Runs jobs one after another. The thread starts with the first job.
#[derive(Default)]
pub struct Worker {
    queue: Option<Sender<Job>>,
    done: Arc<AtomicU32>,
}

impl Worker {
    pub fn run(&mut self, job: impl FnOnce() + Send + 'static) {
        let queue = self.queue.get_or_insert_with(|| {
            let (tx, rx) = channel::<Job>();
            let done = self.done.clone();
            std::thread::spawn(move || {
                for job in rx {
                    job();
                    done.fetch_add(1, Ordering::Release);
                }
            });
            tx
        });
        let _ = queue.send(Box::new(job));
    }
    pub fn done(&self) -> u32 {
        self.done.load(Ordering::Acquire)
    }
}

/// A job that is asked for again and again: a new one starts only after the last has finished.
pub struct Slot<T> {
    value: Arc<Mutex<Option<T>>>,
    busy: Arc<AtomicBool>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Slot { value: Default::default(), busy: Default::default() }
    }
}

impl<T: Send + 'static> Slot<T> {
    pub fn take(&self) -> Option<T> {
        self.value.lock().unwrap().take()
    }
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
    pub fn ask(&self, w: &mut Worker, job: impl FnOnce() -> T + Send + 'static) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let (value, busy) = (self.value.clone(), self.busy.clone());
        w.run(move || {
            let v = job();
            *value.lock().unwrap() = Some(v);
            busy.store(false, Ordering::Release);
        });
    }
}

/// Files of slow sensors. A file is read regularly from the first time somebody asks for it.
#[derive(Default)]
pub struct Sensors {
    files: Arc<Mutex<HashMap<String, Option<String>>>>,
    slot: Slot<()>,
}

impl Sensors {
    /// The last known text, `None` until it is read.
    pub fn read(&self, path: String) -> Option<String> {
        self.files.lock().unwrap().entry(path).or_default().clone()
    }
    pub fn num(&self, path: String) -> Option<f64> {
        self.read(path)?.parse().ok()
    }
    pub fn refresh(&self, w: &mut Worker) {
        let files = self.files.clone();
        self.slot.ask(w, move || {
            let paths: Vec<String> = files.lock().unwrap().keys().cloned().collect();
            for p in paths {
                let v = crate::util::read(&p);
                files.lock().unwrap().insert(p, v);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn asking_does_not_wait() {
        let (mut w, s) = (Worker::default(), Slot::default());
        let t = Instant::now();
        s.ask(&mut w, || std::thread::sleep(Duration::from_millis(100)));
        s.ask(&mut w, || panic!("still busy: must not be queued"));
        assert!(t.elapsed() < Duration::from_millis(50) && s.busy() && s.take().is_none());
        while s.busy() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(s.take().is_some() && s.take().is_none());
        while w.done() < 1 {
            std::thread::yield_now();
        }
    }
    #[test]
    fn sensors_learn_what_is_wanted() {
        let (mut w, s) = (Worker::default(), Sensors::default());
        assert_eq!(s.read("/proc/sys/kernel/ostype".into()), None);
        s.refresh(&mut w);
        while w.done() < 1 {
            std::thread::yield_now();
        }
        assert_eq!(s.read("/proc/sys/kernel/ostype".into()).as_deref(), Some("Linux"));
    }
}
