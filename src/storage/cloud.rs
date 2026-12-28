use super::{Backend, Listing, Reader, check_expected};
use crate::{
    config::{Profile, Protocol},
    model::{Kind, Stamp, combine, parent, validate_key},
};
use anyhow::{Context, Result, bail, ensure};
use opendal::{
    ErrorKind, Metadata, Operator, blocking, layers::TimeoutLayer, options::WriteOptions, services,
};
use std::{io::Read, sync::OnceLock, time::Duration};
use tokio::runtime::{Builder, Runtime};

static IO: OnceLock<Runtime> = OnceLock::new();

pub struct Cloud {
    op: blocking::Operator,
    protocol: Protocol,
}

fn stamp(m: &Metadata) -> Stamp {
    let kind = if m.is_dir() {
        Kind::Folder
    } else if m.is_file() {
        Kind::File
    } else {
        Kind::Link
    };
    let mut s = Stamp::new(
        kind,
        m.content_length(),
        m.last_modified().map(|t| t.into_inner().as_millisecond()).unwrap_or(0),
    );
    s.tag = m.etag().unwrap_or_default().to_string();
    s
}

fn directory(key: &str) -> String {
    if key.is_empty() { String::new() } else { format!("{key}/") }
}

impl Cloud {
    pub fn new(p: &Profile) -> Result<Self> {
        let runtime = IO.get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(4)
                .thread_stack_size(8 * 1024 * 1024)
                .enable_all()
                .build()
                .expect("无法创建网络线程")
        });
        let _guard = runtime.enter();
        let op = match p.protocol {
            Protocol::Sftp => {
                let u = url::Url::parse(&p.address)?;
                let endpoint =
                    format!("ssh://{}:{}", u.host_str().context("缺少服务器名称")?, u.port().unwrap_or(22));
                let root = percent_encoding::percent_decode_str(u.path()).decode_utf8()?;
                if !root.trim_matches('/').is_empty() {
                    validate_key(root.trim_matches('/'))?;
                }
                let mut s = services::Sftp::default()
                    .endpoint(&endpoint)
                    .user(&p.user)
                    .root(&root)
                    .known_hosts_strategy(if p.trust_first { "add" } else { "strict" });
                if !p.private_key.is_empty() {
                    s = s.key(&p.private_key);
                } else if !p.password().is_empty() {
                    s = s.password(p.password());
                }
                Operator::new(s)?
            }
            Protocol::S3 => {
                ensure!(!p.user.is_empty() && !p.password().is_empty(), "请填写访问密钥和密钥密码");
                let region = if p.region.is_empty() { "us-east-1" } else { &p.region };
                let u = url::Url::parse(&p.address)?;
                let root = percent_encoding::percent_decode_str(u.path()).decode_utf8()?;
                let endpoint = u.origin().ascii_serialization();
                let s = services::S3::default()
                    .bucket(&p.bucket)
                    .region(region)
                    .endpoint(&endpoint)
                    .root(&root)
                    .disable_config_load()
                    .disable_ec2_metadata()
                    .access_key_id(&p.user)
                    .secret_access_key(p.password());
                Operator::new(s)?
            }
            Protocol::Azure => Operator::new(
                services::Azblob::default()
                    .container(&p.bucket)
                    .endpoint(&p.address)
                    .account_name(&p.user)
                    .account_key(p.password()),
            )?,
            Protocol::Dropbox => {
                Operator::new(services::Dropbox::default().root(&p.address).access_token(p.password()))?
            }
            Protocol::GoogleDrive => {
                Operator::new(services::Gdrive::default().root(&p.address).access_token(p.password()))?
            }
            Protocol::OneDrive => {
                Operator::new(services::Onedrive::default().root(&p.address).access_token(p.password()))?
            }
            _ => bail!("不支持的远端连接"),
        };
        let op = op.layer(
            TimeoutLayer::new()
                .with_timeout(Duration::from_secs(60))
                .with_io_timeout(Duration::from_secs(90)),
        );
        Ok(Self { op: blocking::Operator::new(op)?, protocol: p.protocol })
    }

    fn upload(&self, key: &str, mut data: Reader, size: u64, opts: WriteOptions) -> Result<()> {
        const CHUNK: u64 = 8 * 1024 * 1024;
        if size <= CHUNK {
            let mut v = Vec::with_capacity(size as usize);
            data.take(size + 1).read_to_end(&mut v)?;
            ensure!(v.len() as u64 == size, "源文件长度已变化");
            self.op.write_options(key, v, opts)?;
            return Ok(());
        }
        let mut writer = self.op.writer_options(key, opts)?;
        let run = (|| -> Result<()> {
            let mut left = size;
            while left > 0 {
                let mut v = vec![0; left.min(CHUNK) as usize];
                data.read_exact(&mut v)?;
                left -= v.len() as u64;
                writer.write(v)?;
            }
            ensure!(data.read(&mut [0])? == 0, "源文件长度变化");
            writer.close()?;
            Ok(())
        })();
        if run.is_err() {
            let _ = writer.abort();
        }
        run
    }
}

impl Backend for Cloud {
    fn list(&self, key: &str) -> Result<Listing> {
        let prefix = directory(key);
        let mut out = Listing::new();
        for item in self.op.lister(&prefix)? {
            let entry = item?;
            let full = entry.path().trim_end_matches('/');
            if full == key {
                continue;
            }
            let name = full.strip_prefix(&prefix).context("服务器返回了其他目录的文件")?;
            ensure!(!name.contains('/'), "目录层级不符，请检查连接");
            let s = stamp(entry.metadata());
            if let Some(before) = out.insert(name.to_owned(), s.clone())
                && (!s.is_dir() || !before.is_dir())
            {
                out.insert(name.to_owned(), Stamp::unavailable(false, "远端存在同名文件和文件夹"));
            }
        }
        Ok(out)
    }

    fn list_tree(&self, key: &str, job: &crate::job::Job) -> Result<Listing> {
        let prefix = directory(key);
        let options = opendal::options::ListOptions { recursive: true, ..Default::default() };
        let mut out = Listing::new();
        for item in self.op.lister_options(&prefix, options)? {
            job.check()?;
            let entry = item?;
            let full = entry.path().trim_end_matches('/');
            if full == key {
                continue;
            }
            let name = full.strip_prefix(&prefix).context("存储桶返回了其他位置的内容")?;
            if let Err(e) = validate_key(name) {
                super::listing_issue(&mut out, format!("无法使用路径 {name:?} · {e}"));
                continue;
            }
            let info = stamp(entry.metadata());
            if out.insert(name.into(), info).is_some() {
                out.insert(name.into(), Stamp::unavailable(false, "存储桶中有同名文件和目录"));
            }
        }
        Ok(out)
    }

    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        match self.op.stat(key) {
            Ok(m) => Ok(Some(stamp(&m))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    fn read(&self, key: &str) -> Result<Reader> {
        Ok(Box::new(self.op.reader(key)?.into_std_read(..)?))
    }
    fn read_from(&self, key: &str, offset: u64, _: &Stamp) -> Result<(Reader, u64)> {
        Ok((Box::new(self.op.reader(key)?.into_std_read(offset..)?), offset))
    }
    fn write(&self, key: &str, data: Reader, source: &Stamp, expected: Option<&Stamp>) -> Result<()> {
        let mut opts = WriteOptions::default();
        if self.protocol == Protocol::Sftp {
            let temp = combine(parent(key), &format!(".bucolic-{}.part", uuid::Uuid::new_v4()));
            let run = (|| -> Result<()> {
                self.upload(&temp, data, source.size, opts)?;
                check_expected(expected, self.stat(key)?.as_ref())?;
                self.op.rename(&temp, key).context("服务器不支持直接替换，原文件已保留")?;
                Ok(())
            })();
            if run.is_err() {
                let _ = self.op.delete(&temp);
            }
            return run;
        }
        if self.protocol == Protocol::S3 {
            if let Some(t) = expected {
                if !t.tag.is_empty() {
                    opts.if_match = Some(t.tag.clone());
                }
            } else {
                opts.if_not_exists = true;
            }
        }
        self.upload(key, data, source.size, opts)
    }
    fn mkdir(&self, key: &str) -> Result<()> {
        if !self.virtual_dirs() {
            self.op.create_dir(&directory(key))?;
        }
        Ok(())
    }
    fn virtual_dirs(&self) -> bool {
        matches!(self.protocol, Protocol::S3 | Protocol::Azure)
    }
    fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        if old.is_dir() {
            ensure!(self.list(key)?.is_empty(), "目录中仍有内容，取消删除");
            if !self.virtual_dirs() {
                self.op.delete(&directory(key))?;
            }
        } else {
            self.op.delete(key)?;
        }
        Ok(())
    }
    fn rename(&self, key: &str, dest: &str, old: &Stamp) -> Result<()> {
        ensure!(!old.is_dir(), "当前服务不支持直接更改目录名");
        self.op.rename(key, dest)?;
        Ok(())
    }
}
