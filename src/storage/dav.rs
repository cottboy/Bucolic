use super::{Backend, Listing, Reader};
use crate::tr;
use crate::{
    config::Profile,
    model::{Kind, Stamp, combine, parent},
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Method, StatusCode, Url,
    blocking::{Body, Client, RequestBuilder, Response},
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, IF_MATCH, IF_NONE_MATCH},
};
use serde::Deserialize;
use std::{io::Read, time::Duration};

const PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/><d:getetag/></d:prop></d:propfind>"#;

#[derive(Deserialize)]
struct MultiStatus {
    #[serde(default, rename = "response")]
    items: Vec<DavItem>,
}
#[derive(Deserialize)]
struct DavItem {
    href: String,
    #[serde(default)]
    propstat: Vec<PropStat>,
}
#[derive(Deserialize)]
struct PropStat {
    status: String,
    prop: Properties,
}
#[derive(Deserialize, Default)]
struct Properties {
    resourcetype: Option<Resource>,
    getcontentlength: Option<String>,
    getlastmodified: Option<String>,
    getetag: Option<String>,
}
#[derive(Deserialize)]
struct Resource {
    collection: Option<Collection>,
}
#[derive(Deserialize)]
struct Collection {}

impl DavItem {
    fn stamp(&self) -> Result<Stamp> {
        let mut p = Properties::default();
        let mut found = false;
        for ps in &self.propstat {
            if ps.status.split_ascii_whitespace().nth(1) != Some("200") {
                continue;
            }
            found = true;
            p.getcontentlength = p.getcontentlength.or_else(|| ps.prop.getcontentlength.clone());
            p.getlastmodified = p.getlastmodified.or_else(|| ps.prop.getlastmodified.clone());
            p.getetag = p.getetag.or_else(|| ps.prop.getetag.clone());
            if ps.prop.resourcetype.as_ref().is_some_and(|v| v.collection.is_some()) {
                return Ok(Stamp::dir());
            }
        }
        ensure!(found, tr!("dav.no_propfind"));
        if self.href.ends_with('/') {
            return Ok(Stamp::dir());
        }
        let size = p
            .getcontentlength
            .as_deref()
            .filter(|s| !s.is_empty())
            .context(tr!("dav.no_length"))?
            .trim()
            .parse()?;
        let modified = p
            .getlastmodified
            .and_then(|s| chrono::DateTime::parse_from_rfc2822(s.trim()).ok())
            .map(|d| d.timestamp_millis())
            .unwrap_or(0);
        let mut stamp = Stamp::new(Kind::File, size, modified);
        stamp.tag = p.getetag.unwrap_or_default().trim().to_string();
        Ok(stamp)
    }
}

pub struct Dav {
    base: Url,
    client: Client,
    user: String,
    password: String,
}

fn segments(url: &Url) -> Result<Vec<String>> {
    url.path_segments()
        .context(tr!("dav.no_path"))?
        .filter(|s| !s.is_empty())
        .map(|s| {
            let name = percent_encoding::percent_decode_str(s).decode_utf8()?.into_owned();
            Ok(name)
        })
        .collect()
}

fn check(response: Response) -> Result<Response> {
    let status = response.status();
    ensure!(status != StatusCode::MULTI_STATUS, tr!("dav.multi_status"));
    if status.is_success() {
        return Ok(response);
    }
    let reason = match status.as_u16() {
        301 | 302 | 307 | 308 => tr!("dav.redirected"),
        401 => tr!("dav.unauthorized"),
        403 => tr!("dav.forbidden"),
        404 => tr!("dav.not_found"),
        405 => tr!("dav.method_not_allowed"),
        409 => tr!("dav.conflict"),
        412 => tr!("dav.precondition"),
        423 => tr!("dav.locked"),
        429 => tr!("dav.too_many_requests"),
        507 => tr!("dav.insufficient_storage"),
        _ => tr!("dav.failed"),
    };
    bail!(tr!("dav.error", status, reason))
}

impl Dav {
    pub fn new(p: &Profile) -> Result<Self> {
        let mut base = Url::parse(&p.address)?;
        if !base.path().ends_with('/') {
            base.path_segments_mut().map_err(|_| anyhow::anyhow!(tr!("dav.bad_address")))?.push("");
        }
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(3600))
            .redirect(reqwest::redirect::Policy::none())
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(32)
            .tcp_keepalive(Duration::from_secs(30))
            .user_agent("Bucolic")
            .build()?;
        Ok(Self { base, client, user: p.user.clone(), password: p.password().to_owned() })
    }

    fn url(&self, key: &str, dir: bool) -> Url {
        let mut u = self.base.clone();
        if !key.is_empty() {
            let mut path = u.path_segments_mut().expect(tr!("dav.checked_address"));
            path.pop_if_empty().extend(key.split('/'));
            if dir {
                path.push("");
            }
        }
        u
    }

    fn request(&self, verb: &str, u: Url) -> RequestBuilder {
        let mut req =
            self.client.request(Method::from_bytes(verb.as_bytes()).expect(tr!("dav.fixed_method")), u);
        if !self.user.is_empty() {
            req = req.basic_auth(&self.user, Some(&self.password));
        }
        req
    }

    fn conditional(&self, req: RequestBuilder, expected: Option<&Stamp>) -> RequestBuilder {
        match expected {
            None => req.header(IF_NONE_MATCH, "*"),
            Some(old) if old.tag.starts_with('"') && old.tag.ends_with('"') => {
                req.header(IF_MATCH, old.tag.as_str())
            }
            _ => req,
        }
    }

    fn properties(
        &self,
        key: &str,
        children: bool,
        job: Option<&crate::job::Job>,
    ) -> Result<Option<(Option<Stamp>, Listing)>> {
        let mut u = self.url(key, children);
        let send = |url: Url| {
            self.request("PROPFIND", url)
                .timeout(Duration::from_secs(90))
                .header("Depth", if children { "1" } else { "0" })
                .header(ACCEPT_ENCODING, "gzip")
                .header(CONTENT_TYPE, "application/xml; charset=utf-8")
                .body(PROPS)
                .send()
        };
        let mut response = send(u.clone())?;
        if !children && response.status().is_redirection() && !u.path().ends_with('/') {
            u = self.url(key, true);
            response = send(u.clone())?;
        }
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if response.status() != StatusCode::MULTI_STATUS {
            response = check(response)?;
        }
        let limit = 128 * 1024 * 1024;
        ensure!(response.content_length().is_none_or(|n| n <= limit), tr!("dav.list_too_large"));
        // 仅压缩清单，普通文件和续传仍按原始字节传输。解压后也限制大小并读到结尾校验完整性。
        let encoding = response.headers().get(CONTENT_ENCODING).map(|v| v.to_str()).transpose()?;
        let reader: Box<dyn Read> = match encoding.unwrap_or("identity").trim().to_ascii_lowercase().as_str()
        {
            "gzip" | "x-gzip" => Box::new(flate2::read::MultiGzDecoder::new(response)),
            "identity" => Box::new(response),
            _ => bail!(tr!("dav.unsupported_encoding")),
        };
        let mut body = Vec::new();
        reader.take(limit + 1).read_to_end(&mut body).context(tr!("dav.list_incomplete"))?;
        ensure!(body.len() as u64 <= limit, tr!("dav.list_too_large"));
        let items: MultiStatus =
            quick_xml::de::from_reader(body.as_slice()).context(tr!("dav.no_folder_info"))?;
        drop(body);
        let root = segments(&u)?;
        let mut list = Listing::new();
        let mut own = None;
        for item in items.items {
            if let Some(job) = job {
                job.inspect_entry()?;
            }
            let href = u.join(&item.href)?;
            ensure!(
                href.origin() == u.origin() && href.query().is_none() && href.fragment().is_none(),
                tr!("dav.foreign_href")
            );
            let parts = segments(&href)?;
            if parts == root {
                own = Some(item.stamp()?);
                continue;
            }
            ensure!(
                children && parts.len() == root.len() + 1 && parts.starts_with(&root),
                tr!("dav.outside_path")
            );
            let name = parts.last().context(tr!("archive.missing_name"))?;
            let stamp = item
                .stamp()
                .unwrap_or_else(|e| Stamp::unavailable(item.href.ends_with('/'), format!("{e:#}")));
            if list.insert(name.clone(), stamp).is_some() {
                list.insert(name.clone(), Stamp::unavailable(false, tr!("dav.duplicate_name")));
            }
        }
        ensure!(own.is_some() || children && !list.is_empty(), tr!("dav.no_self_info"));
        Ok(Some((own, list)))
    }
}

impl Backend for Dav {
    fn list(&self, key: &str, job: Option<&crate::job::Job>) -> Result<Listing> {
        let (own, list) = self.properties(key, true, job)?.context(tr!("dav.folder_missing"))?;
        ensure!(own.is_none_or(|s| s.is_dir()), tr!("dav.not_folder"));
        Ok(list)
    }

    fn stat(&self, key: &str) -> Result<Option<Stamp>> {
        Ok(self.properties(key, false, None)?.and_then(|v| v.0))
    }

    fn read(&self, key: &str) -> Result<Reader> {
        Ok(Box::new(check(self.request("GET", self.url(key, false)).send()?)?))
    }

    fn read_from(&self, key: &str, offset: u64, stamp: &Stamp) -> Result<(Reader, u64)> {
        let mut req = self.conditional(self.request("GET", self.url(key, false)), Some(stamp));
        if offset > 0 {
            req = req.header("Range", format!("bytes={offset}-"));
        }
        let response = check(req.send()?)?;
        if response.status() == StatusCode::PARTIAL_CONTENT {
            let range =
                response.headers().get("Content-Range").context(tr!("dav.no_content_range"))?.to_str()?;
            let expected = format!("bytes {offset}-{}/{}", stamp.size - 1, stamp.size);
            ensure!(range == expected, tr!("dav.bad_content_range"));
            ensure!(
                response.content_length().is_none_or(|n| n == stamp.size - offset),
                tr!("dav.resume_length")
            );
            Ok((Box::new(response), offset))
        } else {
            ensure!(response.status() == StatusCode::OK, tr!("dav.partial_file"));
            ensure!(response.content_length().is_none_or(|n| n == stamp.size), tr!("dav.length_changed"));
            Ok((Box::new(response), 0))
        }
    }

    fn write(&self, key: &str, data: Reader, source: &Stamp, expected: Option<&Stamp>) -> Result<()> {
        let upload = |path: &str, previous: Option<&Stamp>| -> Result<()> {
            let req =
                self.request("PUT", self.url(path, false)).header(CONTENT_TYPE, "application/octet-stream");
            let body = if source.size < 8 * 1024 * 1024 {
                // 先把小文件完整读好，来源变化或读取失败时不向目标发起覆盖请求。
                let mut bytes = Vec::with_capacity(source.size as usize);
                data.take(source.size + 1).read_to_end(&mut bytes)?;
                ensure!(bytes.len() as u64 == source.size, tr!("dav.source_grew"));
                Body::from(bytes)
            } else {
                Body::sized(data, source.size)
            };
            check(self.conditional(req, previous).body(body).send()?)?;
            Ok(())
        };
        if source.size < 8 * 1024 * 1024 {
            return upload(key, expected);
        }
        // 大文件先上传到同一目录的独立路径，确认长度和原文件版本后再替换。
        let temp = combine(parent(key), &format!(".bucolic-{}.part", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            upload(&temp, None)?;
            let staged = self.stat(&temp)?.context(tr!("dav.temp_missing"))?;
            ensure!(staged.file() && staged.size == source.size, tr!("dav.upload_incomplete"));
            super::check_expected(expected, self.stat(key)?.as_ref())?;
            let target = self.url(key, false);
            let request = self
                .request("MOVE", self.url(&temp, false))
                .header("Destination", target.as_str())
                .header("Overwrite", if expected.is_some() { "T" } else { "F" });
            check(self.conditional(request, Some(&staged)).send()?).context(tr!("dav.cannot_move"))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = self.request("DELETE", self.url(&temp, false)).timeout(Duration::from_secs(15)).send();
        }
        result
    }

    fn mkdir(&self, key: &str) -> Result<()> {
        let r = self.request("MKCOL", self.url(key, true)).send()?;
        if r.status() == StatusCode::METHOD_NOT_ALLOWED && self.stat(key)?.is_some_and(|s| s.is_dir()) {
            return Ok(());
        }
        check(r)?;
        Ok(())
    }

    fn delete(&self, key: &str, old: &Stamp) -> Result<()> {
        if old.is_dir() {
            ensure!(self.list(key, None)?.is_empty(), tr!("dav.folder_not_empty"));
        }
        let req = self.request("DELETE", self.url(key, old.is_dir()));
        check(self.conditional(req, Some(old)).send()?)?;
        Ok(())
    }

    fn rename(&self, key: &str, dest: &str, old: &Stamp) -> Result<()> {
        let req = self
            .request("MOVE", self.url(key, old.is_dir()))
            .header("Destination", self.url(dest, old.is_dir()).as_str())
            .header("Overwrite", "F");
        check(self.conditional(req, Some(old)).send()?)?;
        Ok(())
    }
}
