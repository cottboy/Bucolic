use anyhow::{Result, ensure};
use std::{
    io::{self, Read},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::Instant,
};

#[derive(Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    pub bytes: AtomicU64,
    pub resumed: AtomicU64,
    pub retries: AtomicUsize,
    pub scanned: AtomicUsize,
    pub(crate) inspected: AtomicUsize,
    pub failed: AtomicUsize,
    pub paused: AtomicBool,
    pub cancelled: AtomicBool,
    pub detail: Mutex<String>,
    gate: Condvar,
    lock: Mutex<()>,
}

pub type Job = Arc<Progress>;

impl Progress {
    pub fn new() -> Job {
        Arc::new(Self::default())
    }

    pub fn start(&self, total: usize, detail: impl Into<String>) {
        self.total.store(total, Relaxed);
        self.done.store(0, Relaxed);
        *self.detail.lock().unwrap() = detail.into();
    }

    pub fn pause(&self, pause: bool) {
        let _guard = self.lock.lock().unwrap();
        self.paused.store(pause, Relaxed);
        if !pause {
            self.gate.notify_all();
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
        self.pause(false);
    }

    pub fn check(&self) -> Result<()> {
        if self.paused.load(Relaxed) {
            let mut lock = self.lock.lock().unwrap();
            while self.paused.load(Relaxed) && !self.cancelled.load(Relaxed) {
                lock = self.gate.wait(lock).unwrap();
            }
        }
        ensure!(!self.cancelled.load(Relaxed), "已取消，完成的操作已保留");
        Ok(())
    }

    pub fn advance(&self) {
        self.done.fetch_add(1, Relaxed);
    }

    pub fn description(&self, started: Instant) -> String {
        if self.cancelled.load(Relaxed) {
            return "正在停止，请等待当前请求结束…".into();
        }
        let done = self.done.load(Relaxed);
        let total = self.total.load(Relaxed);
        let n = self.bytes.load(Relaxed);
        let scanned = self.scanned.load(Relaxed);
        let inspected = self.inspected.load(Relaxed);
        let mut parts = vec![if self.paused.load(Relaxed) {
            "已暂停".to_owned()
        } else {
            self.detail.try_lock().map(|s| s.clone()).unwrap_or_else(|_| "正在处理".into())
        }];
        if total > 0 {
            parts.push(format!("{done} / {total}"));
        } else {
            if inspected > 0 {
                parts.push(format!("已查询设备上的 {inspected} 项"));
            }
            if scanned > 0 {
                parts.push(format!("已找到 {scanned} 项"));
            }
        }
        let resumed = self.resumed.load(Relaxed);
        if resumed > 0 {
            parts.push(format!("已续传 {}", crate::model::format_size(resumed)));
        }
        if n > 0 {
            let size = crate::model::format_size;
            parts.push(format!(
                "{} · {}/秒",
                size(n),
                size((n as f64 / started.elapsed().as_secs_f64().max(0.1)) as u64)
            ));
        }
        parts.join("    ")
    }
}

pub struct Metered<R> {
    input: R,
    job: Job,
}
impl<R: Read> Metered<R> {
    pub fn new(input: R, job: &Job) -> Self {
        Self { input, job: job.clone() }
    }
}

impl<R: Read> Read for Metered<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.job.check().map_err(io::Error::other)?;
        let n = self.input.read(buf)?;
        self.job.bytes.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

pub fn workers(count: usize) -> Result<rayon::ThreadPool> {
    Ok(rayon::ThreadPoolBuilder::new()
        .num_threads(count.clamp(1, 32))
        .stack_size(8 * 1024 * 1024)
        .thread_name(|id| format!("Bucolic-{id}"))
        .build()?)
}
