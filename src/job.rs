use crate::tr;
use anyhow::{Result, anyhow, ensure};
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
    byte_start: AtomicU64,
    byte_total: AtomicU64,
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

/// 耗时的文件和设备操作独立运行，只把最终结果交回调用方。
/// 即使系统调用迟迟不返回，也不占用界面和定时刷新用的线程。
pub async fn background<T: Send + 'static>(task: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::Builder::new().name(tr!("job.thread").into()).stack_size(12 * 1024 * 1024).spawn(
        move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task))
                .unwrap_or_else(|_| Err(anyhow!(tr!("job.interrupted"))));
            let _ = tx.try_send(result);
        },
    )?;
    rx.recv().await.unwrap_or_else(|_| Err(anyhow!(tr!("job.stopped"))))
}

impl Progress {
    pub fn new() -> Job {
        Arc::new(Self::default())
    }

    pub fn start(&self, total: usize, detail: impl Into<String>) {
        self.byte_total.store(0, Relaxed);
        self.total.store(total, Relaxed);
        self.done.store(0, Relaxed);
        *self.detail.lock().unwrap() = detail.into();
    }

    /// 只统计当前阶段的数据量，避免把之前备份旧文件的大小算进新文件。
    pub fn start_bytes(&self, size: u64, detail: &'static str) {
        self.start(0, detail);
        self.byte_start.store(self.bytes.load(Relaxed), Relaxed);
        self.byte_total.store(size, Relaxed);
    }

    fn byte_progress(&self) -> Option<(u64, u64)> {
        let total = self.byte_total.load(Relaxed);
        let n = self.bytes.load(Relaxed).saturating_sub(self.byte_start.load(Relaxed));
        (total > 0).then_some((n.min(total), total))
    }

    pub fn fraction(&self) -> Option<f32> {
        if let Some((n, total)) = self.byte_progress() {
            return Some(n as f32 / total as f32);
        }
        let total = self.total.load(Relaxed);
        (total > 0).then(|| self.done.load(Relaxed).min(total) as f32 / total as f32)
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
        ensure!(!self.cancelled.load(Relaxed), tr!("job.cancelled"));
        Ok(())
    }

    pub fn advance(&self) {
        self.done.fetch_add(1, Relaxed);
    }

    pub(crate) fn inspect_entry(&self) -> Result<()> {
        self.check()?;
        self.inspected.fetch_add(1, Relaxed);
        Ok(())
    }

    pub fn description(&self, started: Instant) -> String {
        if self.cancelled.load(Relaxed) {
            return tr!("job.stopping").into();
        }
        let done = self.done.load(Relaxed);
        let total = self.total.load(Relaxed);
        let n = self.bytes.load(Relaxed);
        let scanned = self.scanned.load(Relaxed);
        let inspected = self.inspected.load(Relaxed);
        let mut parts = vec![if self.paused.load(Relaxed) {
            tr!("job.paused").to_owned()
        } else {
            self.detail.try_lock().map(|s| s.clone()).unwrap_or_else(|_| tr!("job.working").into())
        }];
        let size = crate::model::format_size;
        let byte_progress = self.byte_progress();
        if let Some((done, total)) = byte_progress {
            parts.push(format!("{} / {}", size(done), size(total)));
        } else if total > 0 {
            parts.push(format!("{done} / {total}"));
        } else {
            if inspected > scanned {
                parts.push(tr!("job.inspected", inspected));
            }
            if scanned > 0 {
                parts.push(tr!("job.found", scanned));
            }
        }
        let resumed = self.resumed.load(Relaxed);
        if resumed > 0 {
            parts.push(tr!("job.resumed", crate::model::format_size(resumed)));
        }
        if n > 0 {
            let rate = size((n as f64 / started.elapsed().as_secs_f64().max(0.1)) as u64);
            if byte_progress.is_some() {
                parts.push(tr!("job.rate", rate));
            } else {
                parts.push(tr!("job.amount_rate", size(n), rate));
            }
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
