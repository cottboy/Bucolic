//! 只把已读取的内容交给本程序的独立进程。还原代码时不打开用户路径，也不加载被比较的程序。
use crate::job::Job;
use crate::tr;
use anyhow::{Context, Result, ensure};
use backtrip::{decompile, metadata, pe};
use std::{
    io::{self, Read, Write},
    process::{Command, Stdio},
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

const READER: &str = "--bucolic-read-code";
const MAX_INPUT: u64 = 32 * 1024 * 1024;
const MAX_SOURCE: u64 = 16 * 1024 * 1024;
const MEMORY: usize = 512 * 1024 * 1024;

#[cfg(windows)]
fn limit_memory() -> Result<()> {
    use windows::{
        Win32::System::{JobObjects::*, Threading::GetCurrentProcess},
        core::Owned,
    };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.ProcessMemoryLimit = MEMORY;
    // 只限制当前的读取进程。系统在组内最后一个进程退出后释放限制。
    unsafe {
        let group = Owned::new(CreateJobObjectW(None, None)?);
        SetInformationJobObject(
            *group,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(*group, GetCurrentProcess())?;
    }
    Ok(())
}

#[cfg(unix)]
fn limit_memory() -> Result<()> {
    let limit = libc::rlimit { rlim_cur: MEMORY as _, rlim_max: MEMORY as _ };
    // 限制当前读取进程的地址空间，主窗口不受影响。
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &limit) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

pub fn run_code_reader() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|s| s == READER) && args.next().is_none() {
        std::process::exit(if read_code().is_ok() { 0 } else { 1 });
    }
}

fn read_code() -> Result<()> {
    limit_memory()?;
    let mut data = Vec::new();
    io::stdin().lock().take(MAX_INPUT + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= MAX_INPUT, tr!("code.input_too_large"));
    let mut types = if data.starts_with(b"\xca\xfe\xba\xbe") {
        vec![decompile::java::decompile_class_file(&data)?]
    } else {
        let image = pe::PeImage::parse(data)?;
        let (root, tables) = metadata::load(&image)?;
        let reader = metadata::Reader::new(&image, &root, &tables)?;
        decompile::decompile_assembly(&reader)?
    };
    ensure!(!types.is_empty(), tr!("code.no_code"));
    types.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    let mut output = io::stdout().lock();
    let mut size = 0;
    for item in types {
        size += item.source.len() as u64 + 1;
        ensure!(size <= MAX_SOURCE, tr!("code.output_too_large"));
        writeln!(output, "{}", item.source)?;
    }
    output.flush()?;
    Ok(())
}

pub(super) fn source(bytes: &[u8], job: &Job) -> Result<String> {
    ensure!(bytes.len() as u64 <= MAX_INPUT, tr!("code.input_limit"));
    job.check()?;
    let mut cmd = Command::new(std::env::current_exe()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
    }
    let mut child = cmd
        .arg(READER)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context(tr!("code.reader_failed"))?;
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    thread::scope(|scope| {
        // 传输和等待分开进行，避免输入损坏时卡在管道读写上，用户仍可停止。
        let pipe = scope.spawn(move || -> io::Result<String> {
            input.write_all(bytes)?;
            drop(input);
            let mut code = String::new();
            output.take(MAX_SOURCE + 1).read_to_string(&mut code)?;
            Ok(code)
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None)
                    if !job.cancelled.load(Ordering::Relaxed)
                        && start.elapsed() < Duration::from_secs(15) =>
                {
                    thread::sleep(Duration::from_millis(20))
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    job.check()?;
                    result?;
                    anyhow::bail!(tr!("code.timeout"));
                }
            }
        };
        ensure!(status.success(), tr!("code.failed"));
        let code = pipe.join().map_err(|_| anyhow::anyhow!(tr!("code.read_interrupted")))??;
        ensure!(
            code.len() as u64 <= MAX_SOURCE
                && !code.trim().is_empty()
                && !code.contains('\0')
                && code.lines().count() <= 1_000_000,
            tr!("code.bad_result")
        );
        Ok(code)
    })
}
