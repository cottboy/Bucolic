use super::{Comparison, Status, canonical};
use crate::{
    job::{Job, Metered},
    model::{Side, leaf},
    text::Document,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::atomic::Ordering::Relaxed,
};

const MAX_BYTES: u64 = 16 * 1024 * 1024;

pub struct Query {
    pattern: Regex,
    pub side: Option<Side>,
}

impl Query {
    pub fn new(value: &str, regex: bool, case: bool, side: Option<Side>) -> Result<Self> {
        ensure!(!value.is_empty() && value.len() <= 2048, "请输入要查找的内容，最长 2048 字节");
        let pattern = if regex { value.to_owned() } else { regex::escape(value) };
        let pattern = RegexBuilder::new(&pattern)
            .case_insensitive(!case)
            .size_limit(4 * 1024 * 1024)
            .build()
            .context("请检查搜索表达式")?;
        Ok(Self { pattern, side })
    }
}

pub struct Hit {
    pub row: usize,
    pub side: Side,
    pub line: usize,
    pub column: usize,
    pub preview: String,
}

#[derive(Default)]
pub struct Found {
    pub hits: Vec<Hit>,
    pub skipped: usize,
    pub problems: Vec<String>,
    pub checked: usize,
}
impl Found {
    pub fn summary(&self) -> String {
        format!(
            "检查 {} 份文件，匹配 {} 份，跳过 {} 份，读取失败 {} 份",
            self.checked,
            self.hits.len(),
            self.skipped,
            self.problems.len()
        )
    }
}

enum Outcome {
    Found(Hit),
    Missing,
    Skip,
}

impl Comparison {
    /// 在当前结果里找文字，每个文件只展示首次匹配，避免高频词耗尽内存。
    pub fn search(&self, scope: &BTreeSet<usize>, expand: bool, query: &Query, job: &Job) -> Result<Found> {
        let case = self.options.match_case;
        let dirs: BTreeSet<_> = scope
            .iter()
            .filter_map(|&i| self.rows.get(i))
            .filter(|r| r.is_dir())
            .map(|r| canonical(&r.path, case))
            .collect();
        let mut targets = vec![];
        for (i, row) in self.rows.iter().enumerate() {
            if row.is_dir() || row.status == Status::Skipped {
                continue;
            }
            if !scope.is_empty()
                && !scope.contains(&i)
                && !(expand
                    && row
                        .path
                        .match_indices('/')
                        .any(|(pos, _)| dirs.contains(&canonical(&row.path[..pos], case))))
            {
                continue;
            }
            for side in Side::BOTH {
                if query.side.is_some_and(|s| s != side) {
                    continue;
                }
                if let Some(it) = row.item(side)
                    && it.stamp.file()
                {
                    targets.push((i, side, it));
                }
            }
        }
        ensure!(!targets.is_empty(), "没有可以搜索的文件");
        job.start(targets.len(), "正在文件内容中查找");
        let mut found = Found::default();
        for batch in targets.chunks(256) {
            job.check()?;
            let results = batch
                .par_iter()
                .map(|&(row, side, item)| {
                    let result = (|| -> Result<Outcome> {
                        job.check()?;
                        let store = &self.stores[side.index()];
                        if !store.readable() || item.stamp.size > MAX_BYTES {
                            return Ok(Outcome::Skip);
                        }
                        let mut bytes = vec![];
                        Metered::new(store.read(&item.path)?, job)
                            .take(MAX_BYTES + 1)
                            .read_to_end(&mut bytes)?;
                        ensure!(bytes.len() as u64 == item.stamp.size, "长度已变化，请刷新");
                        let Ok(doc) = Document::parse(&bytes) else {
                            return Ok(Outcome::Skip);
                        };
                        for line in 0..doc.count() {
                            if line % 1024 == 0 {
                                job.check()?;
                            }
                            let text = doc.line(line);
                            if let Some(value) = query.pattern.find(text) {
                                let column = text[..value.start()].chars().count();
                                let preview =
                                    text.chars().skip(column.saturating_sub(28)).take(145).collect();
                                return Ok(Outcome::Found(Hit { row, side, line, column, preview }));
                            }
                        }
                        Ok(Outcome::Missing)
                    })();
                    job.advance();
                    result.map_err(|e| format!("{side}  {}   {e:#}", item.path))
                })
                .collect::<Vec<_>>();
            job.check()?;
            for result in results {
                match result {
                    Ok(Outcome::Found(hit)) => {
                        found.checked += 1;
                        found.hits.push(hit);
                    }
                    Ok(Outcome::Missing) => found.checked += 1,
                    Ok(Outcome::Skip) => found.skipped += 1,
                    Err(message) => {
                        found.problems.push(message);
                        job.failed.fetch_add(1, Relaxed);
                    }
                }
            }
        }
        Ok(found)
    }

    /// 在不同子目录中自动找到唯一对应的同名文件。多份同名文件交由用户手动指定。
    pub fn moved_names(&self) -> (Vec<[usize; 2]>, usize) {
        let mut groups = BTreeMap::<String, [Vec<usize>; 2]>::new();
        for (i, r) in self.rows.iter().enumerate() {
            if !r.is_dir()
                && let Some(side) = r.status.single()
            {
                let name = canonical(leaf(&r.path), self.options.match_case);
                groups.entry(name).or_default()[side.index()].push(i);
            }
        }
        let mut pairs = vec![];
        let mut multiple = 0;
        for [l, r] in groups.into_values() {
            if let ([a], [b]) = (l.as_slice(), r.as_slice()) {
                pairs.push([*a, *b]);
            } else if !l.is_empty() && !r.is_empty() {
                multiple += 1;
            }
        }
        (pairs, multiple)
    }
}
