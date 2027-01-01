use super::{Backend, Listing, Reader, check_expected};
use crate::tr;
use crate::{
    config::Profile,
    model::{Kind, Stamp, combine, millis, parent, validate_key},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{self, Read},
    net::{TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use suppaftp::{
    FtpError, NativeTlsConnector, NativeTlsFtpStream, Status, TlsStream, TransferStream,
    list::{File, ListParser},
    types::FileType,
};

type Pool = Arc<Mutex<Vec<(Instant, NativeTlsFtpStream)>>>;

pub struct Ftps {
    profile: Profile,
    host: String,
    port: u16,
    root: String,
    pool: Pool,
}

fn stamp(f: &File) -> Stamp {
    let kind = if f.is_directory() {
        Kind::Folder
    } else if f.is_file() {
        Kind::File
    } else {
        Kind::Link
    };
    Stamp::new(kind, f.size() as u64, millis(f.modified()))
}

fn unsupported(e: &FtpError) -> bool {
    matches!(e, FtpError::UnexpectedResponse(r) if matches!(r.status, Status::BadCommand | Status::NotImplemented | Status::NotImplementedParameter | Status::BadArguments))
}

fn missing(e: &FtpError) -> bool {
    matches!(e, FtpError::UnexpectedResponse(r) if r.status == Status::FileUnavailable)
}

impl Ftps {
    pub fn new(profile: &Profile) -> Result<Self> {
        let u = url::Url::parse(&profile.address)?;
        let host = u.host_str().context(tr!("ftps.no_host"))?.to_owned();
        let root = percent_encoding::percent_decode_str(u.path()).decode_utf8()?.trim_matches('/').to_owned();
        if !root.is_empty() {
            validate_key(&root)?;
        }
        Ok(Self { profile: profile.clone(), host, port: u.port().unwrap_or(21), root, pool: Pool::default() })
    }

    fn connect(&self) -> Result<NativeTlsFtpStream> {
        // 先释放连接池的锁，探测一条空闲连接时不阻塞其他传输。
        let idle = self.pool.lock().unwrap().pop();
        if let Some((since, mut conn)) = idle {
            if since.elapsed() < Duration::from_secs(10) {
                return Ok(conn);
            }
            if since.elapsed() < Duration::from_secs(90) {
                conn.get_ref().set_read_timeout(Some(Duration::from_secs(3)))?;
                conn.get_ref().set_write_timeout(Some(Duration::from_secs(3)))?;
                if conn.noop().is_ok() {
                    conn.get_ref().set_read_timeout(Some(Duration::from_secs(60)))?;
                    conn.get_ref().set_write_timeout(Some(Duration::from_secs(60)))?;
                    return Ok(conn);
                }
            }
        }
        let mut socket = None;
        for addr in (self.host.as_str(), self.port).to_socket_addrs()? {
            if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
                socket = Some(s);
                break;
            }
        }
        let socket = socket.context(tr!("ftps.connect_failed"))?;
        socket.set_read_timeout(Some(Duration::from_secs(60)))?;
        socket.set_write_timeout(Some(Duration::from_secs(60)))?;
        socket.set_nodelay(true)?;
        // 必须先完成加密并验证服务器证书，之后才允许发送账号和密码。
        let mut conn = NativeTlsFtpStream::connect_with_stream(socket)?
            .into_secure(NativeTlsConnector::from(native_tls::TlsConnector::new()?), &self.host)?;
        conn.set_passive_nat_workaround(true);
        conn = conn.passive_stream_builder(|addr| {
            let s = TcpStream::connect_timeout(&addr, Duration::from_secs(12))
                .map_err(FtpError::ConnectionError)?;
            s.set_read_timeout(Some(Duration::from_secs(90))).map_err(FtpError::ConnectionError)?;
            s.set_write_timeout(Some(Duration::from_secs(90))).map_err(FtpError::ConnectionError)?;
            Ok(s)
        });
        let user = if self.profile.user.is_empty() { "anonymous" } else { self.profile.user.as_str() };
        conn.login(user, self.profile.password()).context(tr!("ftps.login_failed"))?;
        conn.transfer_type(FileType::Binary)?;
        if !self.root.is_empty() {
            conn.cwd(format!("/{}", self.root))?;
        }
        Ok(conn)
    }

    fn use_conn<T>(&self, action: impl FnOnce(&mut NativeTlsFtpStream) -> Result<T>) -> Result<T> {
        let mut conn = self.connect()?;
        let value = action(&mut conn)?;
        self.pool.lock().unwrap().push((Instant::now(), conn));
        Ok(value)
    }

    /// 优先只问这一个文件，老服务器则分别取大小和时间，避免 LIST 整个父目录。
    fn info(conn: &mut NativeTlsFtpStream, key: &str) -> Result<Option<Stamp>> {
        match conn.mlst(Some(key)) {
            Ok(v) => return Ok(Some(stamp(&ListParser::parse_mlst(&v)?))),
            Err(e) if missing(&e) => return Ok(None),
            Err(e) if !unsupported(&e) => return Err(e.into()),
            _ => {}
        }
        let size = match conn.size(key) {
            Ok(n) => n as u64,
            Err(e) if missing(&e) => {
                let cwd = conn.pwd()?;
                if conn.cwd(key).is_err() {
                    return Ok(None);
                }
                conn.cwd(cwd)?;
                return Ok(Some(Stamp::dir()));
            }
            Err(e) => return Err(e.into()),
        };
        let ms = conn
            .mdtm(key)
            .ok()
            .and_then(|v| v.to_string().parse::<chrono::NaiveDateTime>().ok())
            .map(|v| v.and_utc().timestamp_millis())
            .unwrap_or_default();
        Ok(Some(Stamp::new(Kind::File, size, ms)))
    }
}

struct Download<T: TlsStream> {
    data: Option<TransferStream<T>>,
    conn: Option<NativeTlsFtpStream>,
    pool: Pool,
}

impl<T: TlsStream> Read for Download<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(data) = &mut self.data else { return Ok(0) };
        let count = data.read(buf)?;
        if count == 0 && !buf.is_empty() {
            self.data.take().unwrap().finish().map_err(io::Error::other)?;
            if let Some(c) = self.conn.take() {
                self.pool.lock().unwrap().push((Instant::now(), c));
            }
        }
        Ok(count)
    }
}

impl Backend for Ftps {
    fn list(&self, key: &str, job: Option<&crate::job::Job>) -> Result<Listing> {
        self.use_conn(|conn| {
            let arg = (!key.is_empty()).then_some(key);
            let (lines, mlsd) = match conn.mlsd(arg) {
                Ok(lines) => (lines, true),
                Err(e) if unsupported(&e) => (conn.list(arg)?, false),
                Err(e) => return Err(e.into()),
            };
            let mut entries = Listing::new();
            for line in lines {
                if let Some(job) = job {
                    job.inspect_entry()?;
                }
                let f =
                    if mlsd {
                        if line.split_whitespace().next().unwrap_or("").split(';').any(|v| {
                            v.eq_ignore_ascii_case("type=cdir") || v.eq_ignore_ascii_case("type=pdir")
                        }) {
                            continue;
                        }
                        ListParser::parse_mlsd(&line)
                    } else {
                        if line.trim().is_empty() || line.starts_with("total ") {
                            continue;
                        }
                        ListParser::parse_posix(&line).or_else(|_| ListParser::parse_dos(&line))
                    };
                let Ok(f) = f else {
                    super::listing_issue(&mut entries, tr!("ftps.unreadable_entry", line));
                    continue;
                };
                if matches!(f.name(), "." | "..") {
                    continue;
                }
                if entries.insert(f.name().to_owned(), stamp(&f)).is_some() {
                    entries
                        .insert(f.name().to_owned(), Stamp::unavailable(false, tr!("ftps.duplicate_name")));
                }
            }
            Ok(entries)
        })
    }
    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        self.use_conn(|conn| Self::info(conn, key))
    }
    fn read(&self, key: &str) -> Result<Reader> {
        self.read_from(key, 0, &Stamp::dir()).map(|r| r.0)
    }
    fn read_from(&self, key: &str, offset: u64, _: &Stamp) -> Result<(Reader, u64)> {
        let mut conn = self.connect()?;
        let start = if offset > 0 && conn.resume_transfer(offset.try_into()?).is_ok() { offset } else { 0 };
        let data = conn.retr_as_stream(key)?;
        Ok((Box::new(Download { data: Some(data), conn: Some(conn), pool: self.pool.clone() }), start))
    }
    fn write(&self, key: &str, mut data: Reader, source: &Stamp, expected: Option<&Stamp>) -> Result<()> {
        self.use_conn(|conn| {
            let tmp = combine(parent(key), &format!(".bucolic-{}.part", uuid::Uuid::new_v4()));
            let run = (|| -> Result<()> {
                let size = conn.put_file(&tmp, &mut data)?;
                ensure!(size == source.size, tr!("cloud.source_grew"));
                if source.modified != 0
                    && let Some(t) = chrono::DateTime::from_timestamp_millis(source.modified)
                {
                    let _ = conn.custom_command(
                        format!("MFMT {} {tmp}", t.format("%Y%m%d%H%M%S")),
                        &[Status::File, Status::RequestedFileActionOk],
                    );
                }
                check_expected(expected, Self::info(conn, key)?.as_ref())?;
                if let Err(error) = conn.rename(tmp.as_str(), key) {
                    if expected.is_none() || !missing(&error) {
                        return Err(error.into());
                    }
                    // 部分 FTPS 服务器禁止直接替换。先保留旧文件，新文件就位后再清理。
                    check_expected(expected, Self::info(conn, key)?.as_ref())?;
                    let previous = combine(parent(key), &format!(".bucolic-{}.old", uuid::Uuid::new_v4()));
                    conn.rename(key, previous.as_str()).context(tr!("ftps.cannot_stage"))?;
                    if let Err(e) = conn.rename(tmp.as_str(), key) {
                        conn.rename(previous.as_str(), key)
                            .with_context(|| tr!("ftps.replace_failed", previous))?;
                        bail!(tr!("ftps.replace_restored", e));
                    }
                    conn.rm(&previous).with_context(|| tr!("ftps.old_kept", previous))?;
                }
                Ok(())
            })();
            if run.is_err() {
                let _ = conn.rm(tmp);
            }
            run
        })
    }
    fn mkdir(&self, key: &str) -> Result<()> {
        self.use_conn(|conn| {
            if let Err(e) = conn.mkdir(key)
                && !Self::info(conn, key)?.is_some_and(|s| s.is_dir())
            {
                bail!(tr!("ftps.mkdir_failed", e));
            }
            Ok(())
        })
    }
    fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        self.use_conn(|conn| {
            if old.is_dir() {
                conn.rmdir(key)?;
            } else {
                conn.rm(key)?;
            }
            Ok(())
        })
    }
    fn rename(&self, key: &str, dest: &str, _: &Stamp) -> Result<()> {
        self.use_conn(|conn| {
            conn.rename(key, dest)?;
            Ok(())
        })
    }
}
