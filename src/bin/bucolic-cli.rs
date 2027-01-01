use anyhow::{Context, Result, bail, ensure};
use bucolic::{
    compare::{Comparison, canonical, single_tree},
    config::{CompareBy, Session, Settings, atomic_file},
    files::{Data, Loaded},
    job::{Progress, workers},
    merge::{Decision, FolderMerge},
    model::{Mode, Side, extension, format_size, millis, validate_key},
    report,
    storage::{Hub, Snapshot, pack_zip},
    sync::{Plan, Strategy, save_file},
    text::{self, Document, MAX_TEXT},
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    time::SystemTime,
};

#[derive(Parser)]
#[command(
    name = "bucolic-cli",
    about = "Bucolic 文件比较、合并与同步",
    disable_version_flag = true,
    disable_help_subcommand = true,
    help_template = "{about}\n\n用法  {usage}\n\n{all-args}\n桌面程序中保存的连接可写成 @连接名/子目录。地址请勿夹带账号与密码。"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// 同时处理的文件数，范围 1 到 32
    #[arg(long, global = true)]
    workers: Option<usize>,
    /// 强制重新获取远端文件列表
    #[arg(long, global = true)]
    refresh: bool,
    /// 写入后重新读取并核对两侧内容
    #[arg(long, global = true)]
    verify: bool,
}

#[derive(Subcommand)]
enum Command {
    /// 比较两个文件、文件夹、压缩包或快照
    Compare {
        #[command(flatten)]
        pair: Pair,
        /// 选择查看方式，默认自动识别
        #[arg(long, value_enum, default_value = "auto")]
        mode: View,
        /// 导出 HTML、CSV、TSV 或 JSON 报告
        #[arg(long)]
        report: Option<PathBuf>,
        /// 在报告中仅显示有变化的行
        #[arg(long)]
        differences: bool,
        /// 有差异时返回退出码 1
        #[arg(long)]
        check: bool,
    },
    /// 直接向目标目录传输一个文件，不读取目录列表
    Send {
        source: String,
        folder: String,
        #[arg(long, default_value = "")]
        name: String,
        /// 确认传输，目标已有同名文件时会覆盖
        #[arg(long)]
        apply: bool,
    },
    /// 同步两个文件夹，默认只预览
    Sync {
        #[command(flatten)]
        pair: Pair,
        #[arg(long, value_enum)]
        strategy: Direction,
        /// 仅处理指定的相对路径，可重复填写
        #[arg(long = "only")]
        selection: Vec<String>,
        /// 确认执行上述同步方式
        #[arg(long)]
        apply: bool,
    },
    /// 合并两个版本，可选共同原稿
    Merge {
        #[command(flatten)]
        pair: Pair,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        output: String,
        /// 合并文件夹，输出目录需已存在
        #[arg(long)]
        folders: bool,
        /// 遇到冲突时采用指定一侧，默认只报告冲突
        #[arg(long, value_enum)]
        prefer: Option<Preference>,
        /// 确认写入结果
        #[arg(long)]
        apply: bool,
    },
    /// 生成不含文件内容的目录快照
    Snapshot { path: String, output: PathBuf },
    /// 把本地或远端文件夹打包为 ZIP
    Pack { path: String, output: PathBuf },
    /// 生成统一格式文本补丁
    Diff {
        left: String,
        right: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// 将补丁应用到文本，结果保存为新文件
    Patch { source: String, patch: String, output: PathBuf },
    /// 列出已收藏的会话
    Sessions,
    /// 按收藏编号重新比较，也可以指定同步方向
    Run {
        number: usize,
        #[arg(long, value_enum)]
        strategy: Option<Direction>,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        report: Option<PathBuf>,
    },
    /// 按 JSON 清单逐项比较或同步，默认只预览同步操作
    Batch {
        script: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// 只列出连接名与类型，省略登录信息
    Connections,
}

#[derive(Args)]
struct Pair {
    /// 左侧位置
    left: String,
    /// 右侧位置
    right: String,
    /// 文件夹核对规则
    #[arg(long, value_enum, default_value = "smart")]
    by: By,
    /// 只包含匹配的文件名，例如 *.txt;*.md
    #[arg(long, default_value = "")]
    include: String,
    /// 排除文件或目录，例如 .git;*.tmp
    #[arg(long, default_value = "")]
    exclude: String,
    /// 左侧配对名称，例如 *_旧版.txt
    #[arg(long, default_value = "")]
    pair_left: String,
    /// 右侧配对名称，例如 *_新版.txt
    #[arg(long, default_value = "")]
    pair_right: String,
    /// 仅比较当前层级
    #[arg(long)]
    shallow: bool,
    /// 文件名区分大小写
    #[arg(long)]
    case_sensitive: bool,
    /// 文本忽略空白字符
    #[arg(long)]
    ignore_spaces: bool,
    /// 文本忽略大小写
    #[arg(long)]
    ignore_case: bool,
    /// 文本忽略空行
    #[arg(long)]
    ignore_blank: bool,
    /// 文本忽略换行格式
    #[arg(long)]
    ignore_eol: bool,
    /// 文本忽略代码注释
    #[arg(long)]
    ignore_comments: bool,
    /// 文本忽略匹配指定表达式的部分
    #[arg(long, default_value = "")]
    ignore_pattern: String,
}

#[derive(ValueEnum, Clone, Copy)]
enum By {
    Smart,
    Time,
    Size,
    Content,
    Text,
}
#[derive(ValueEnum, Clone, Copy)]
enum View {
    Auto,
    Folders,
    Text,
    Hex,
    Table,
    Image,
    Media,
    Version,
    Registry,
}
#[derive(ValueEnum, Clone, Copy)]
enum Preference {
    Left,
    Right,
}
#[derive(ValueEnum, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Direction {
    Right,
    Left,
    FillRight,
    FillLeft,
    Both,
    Newer,
    MirrorRight,
    MirrorLeft,
}

impl Direction {
    fn strategy(self) -> Strategy {
        use Side::{Left, Right};
        match self {
            Self::Right => Strategy::Copy(Left),
            Self::Left => Strategy::Copy(Right),
            Self::FillRight => Strategy::Missing(Left),
            Self::FillLeft => Strategy::Missing(Right),
            Self::Both => Strategy::FillBoth,
            Self::Newer => Strategy::Newer,
            Self::MirrorRight => Strategy::Mirror(Left),
            Self::MirrorLeft => Strategy::Mirror(Right),
        }
    }
}

impl Pair {
    fn session(self, view: View) -> Session {
        let mut session = Session { paths: [self.left, self.right], ..Default::default() };
        let left = &session.paths[0];
        session.mode = match view {
            View::Auto => bucolic::launcher::auto_mode(left),
            View::Folders => Mode::Folders,
            View::Text => Mode::Text,
            View::Hex => Mode::Hex,
            View::Table => Mode::Table,
            View::Image => Mode::Image,
            View::Media => Mode::Media,
            View::Version => Mode::Version,
            View::Registry => Mode::Registry,
        };
        let options = &mut session.options;
        options.compare = match self.by {
            By::Smart => CompareBy::Smart,
            By::Time => CompareBy::Quick,
            By::Content => CompareBy::Content,
            By::Size => CompareBy::Size,
            By::Text => CompareBy::Text,
        };
        options.include = self.include;
        options.exclude = self.exclude;
        options.pairing = [self.pair_left, self.pair_right];
        options.recursive = !self.shallow;
        options.match_case |= self.case_sensitive;
        let text = &mut options.text;
        text.whitespace = self.ignore_spaces;
        text.case = self.ignore_case;
        text.blank = self.ignore_blank;
        text.line_endings = self.ignore_eol;
        text.comments = self.ignore_comments;
        text.pattern = self.ignore_pattern;
        session
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    left: String,
    right: String,
    #[serde(default)]
    strategy: Option<Direction>,
    #[serde(default)]
    only: Vec<String>,
    #[serde(default)]
    exclude: String,
    #[serde(default)]
    include: String,
    #[serde(default)]
    content: bool,
    #[serde(default)]
    report: Option<PathBuf>,
}

struct Engine {
    hub: std::sync::Arc<Hub>,
    cfg: Settings,
    refresh: bool,
}

impl Engine {
    fn compare(&self, s: &Session, report: Option<PathBuf>, diffs: bool) -> Result<bool> {
        let job = Progress::new();
        if let Some(path) = &report {
            validate_output(path)?;
        }
        if s.mode.folder() {
            let cmp = Comparison::compare_paths(&self.hub, s, &self.cfg, self.refresh, &job)?;
            let sum = &cmp.summary;
            println!("{}", sum.describe());
            println!("读取目录 {} 个，复用 {} 个，用时 {} 毫秒", sum.fetched, sum.cached, sum.elapsed_ms);
            for r in cmp.rows.iter().filter(|r| r.status.different()) {
                println!("{}\t{}\t{}", r.status_label(), r.display_path(), r.detail);
            }
            if let Some(path) = report {
                report::folders(&cmp, diffs).save(&path, &job)?;
            }
            ensure!(sum.errors == 0, "有文件未能比较");
            return Ok(sum.different() != 0);
        }
        let result = Loaded::open(&self.hub, s, &self.cfg, &job)?;
        let n = match &result.data {
            Data::Text(t) => t.diff.hunks.len(),
            Data::Table(g) => g.rows.iter().map(|r| r.changed.len()).sum(),
            Data::Image(i) => i.changed as usize,
            Data::Hex(h) => h.different.len(),
            Data::Properties(p) => p.iter().filter(|v| v.different()).count(),
        };
        println!("{}，共 {n} 处差异", result.comparison_label());
        if let Some(path) = report {
            if let Data::Image(p) = &result.data
                && extension(&path.to_string_lossy()) == "png"
            {
                atomic_file(&path, &p.png()?)?;
            } else {
                report::files(&result, diffs).save(&path, &job)?;
            }
        }
        Ok(n != 0)
    }

    fn sync(&self, s: &Session, direction: Direction, selection: Vec<String>, apply: bool) -> Result<()> {
        ensure!(s.mode.folder(), "同步需要选择两个文件夹");
        let mut cmp =
            Comparison::selected_paths(&self.hub, s, &self.cfg, self.refresh, &selection, &Progress::new())?;
        let mut chosen = BTreeSet::new();
        for key in selection {
            let key = key.replace('\\', "/");
            validate_key(&key)?;
            let i = cmp
                .rows
                .iter()
                .position(|r| {
                    r.items.iter().flatten().any(|it| {
                        canonical(&it.path, s.options.match_case) == canonical(&key, s.options.match_case)
                    })
                })
                .with_context(|| format!("比较结果中未找到 {key}"))?;
            chosen.insert(i);
        }
        let plan = Plan::build(&cmp, direction.strategy(), &chosen)?;
        println!("{}    {}", plan.strategy.label(), plan.summary());
        for item in &plan.operations {
            println!("{}", item.description());
        }
        for (i, why) in &plan.skipped {
            println!("跳过 {}    {why}", cmp.rows[*i].path);
        }
        if apply {
            let out = plan.run(&cmp, &self.cfg, &Progress::new())?;
            out.apply(&mut cmp);
            println!("{}", out.summary());
            for (_, err) in &out.errors {
                eprintln!("{err}");
            }
            ensure!(out.errors.is_empty() && !out.cancelled, "有操作未完成");
        } else {
            println!("当前只预览。需要执行时添加 --apply。");
        }
        Ok(())
    }

    fn merge(&self, session: Session, prefer: Option<Preference>, apply: bool) -> Result<()> {
        let job = Progress::new();
        if session.mode.folder() {
            let cmp = Comparison::compare_paths(&self.hub, &session, &self.cfg, self.refresh, &job)?;
            let mut merge = FolderMerge::prepare(&cmp, &session, &self.hub, &self.cfg, &job)?;
            for (idx, d) in merge.choices.iter_mut().enumerate() {
                if let Decision::Conflict(reason) = d {
                    let row = &cmp.rows[idx];
                    println!("冲突    {}    {reason}", row.path);
                    if let Some(pref) = prefer {
                        let side = if matches!(pref, Preference::Left) { Side::Left } else { Side::Right };
                        if row.stamp(side).is_some_and(|s| s.file()) && !row.is_dir() {
                            *d = Decision::Use(side);
                        }
                    }
                }
            }
            let out = self.hub.folder(&session.output, &self.cfg)?;
            let plan = merge.plan(&cmp, out, &job)?;
            println!("{}", plan.summary());
            if apply {
                let errors = plan.run(&cmp, &self.cfg, &job)?;
                for e in &errors {
                    eprintln!("{e}");
                }
                ensure!(errors.is_empty(), "合并有 {} 个错误", errors.len());
            }
        } else {
            let content = Loaded::open(&self.hub, &session, &self.cfg, &job)?;
            let Data::Text(t) = content.data else {
                bail!("请使用文本文件");
            };
            let (output, n) = if let Some(base) = t.base {
                text::auto_merge(&base.text, &t.docs[0].text, &t.docs[1].text)
            } else {
                ensure!(
                    prefer.is_some() || t.diff.hunks.is_empty(),
                    "两方合并需用 --prefer 指定冲突时取哪一侧，或在桌面程序中手动选择"
                );
                let which = if matches!(prefer, Some(Preference::Right)) { 1 } else { 0 };
                (t.docs[which].text.to_string(), 0)
            };
            let output = if n > 0 {
                let choice = match prefer {
                    Some(Preference::Left) => text::Choice::Left,
                    Some(Preference::Right) => text::Choice::Right,
                    None => bail!("仍有 {n} 处冲突，未写入。请在桌面程序中处理。"),
                };
                text::resolve_conflicts(&output, choice, n)?
            } else {
                output
            };
            let target = self.hub.file(&session.output, &self.cfg)?;
            for source in &content.sources {
                source.check_code_output(&target)?;
            }
            for source in session.paths.iter().chain([&session.base]).filter(|v| !v.is_empty()) {
                ensure!(
                    !self.hub.file(source, &self.cfg)?.same_as(&target),
                    "请把合并结果保存到独立文件，保护原稿与两侧文件"
                );
            }
            let old = target.stat()?;
            let data = t.docs[0].codec.encode(&output)?;
            println!(
                "{} {}，大小 {}",
                if old.is_some() { "覆盖" } else { "新建" },
                session.output,
                format_size(data.len() as u64)
            );
            if apply {
                save_file(&target, data, old.as_ref(), &self.cfg, &job)?;
            }
        }
        if !apply {
            println!("仅预览，添加 --apply 写入结果。");
        }
        Ok(())
    }

    fn load_text(&self, path: &str) -> Result<Document> {
        Document::parse(&self.hub.file(path, &self.cfg)?.read(MAX_TEXT)?)
    }
}

fn send(engine: &Engine, source: &str, folder: &str, name: &str, apply: bool) -> Result<()> {
    let start = std::time::Instant::now();
    let transfer = bucolic::sync::Transfer::prepare(&engine.hub, &engine.cfg, source, folder, name)?;
    println!(
        "{} {}  →  {}  （{}）",
        if transfer.old.is_some() { "覆盖" } else { "新增" },
        transfer.from.path(),
        transfer.to.path(),
        format_size(transfer.source.size)
    );
    if apply {
        transfer.run(&engine.cfg, &Progress::new())?;
        println!("传输成功，含目标检查共耗时 {} 毫秒", start.elapsed().as_millis());
    } else {
        println!("当前仅预览，添加 --apply 执行。");
    }
    Ok(())
}

fn validate_output(path: &Path) -> Result<()> {
    ensure!(!path.try_exists()?, "输出文件已存在，请指定新文件名：{}", path.display());
    Ok(())
}

fn run(cli: Cli) -> Result<bool> {
    let mut cfg = Settings::load()?;
    if let Some(n) = cli.workers {
        ensure!((1..=32).contains(&n), "并行数量应为 1 到 32");
        cfg.workers = n;
    }
    cfg.verify |= cli.verify;
    let e = Engine { cfg, hub: Hub::new(), refresh: cli.refresh };
    match cli.command {
        Command::Compare { pair, mode, report, differences, check } => {
            let diff = e.compare(&pair.session(mode), report, differences)?;
            return Ok(check && diff);
        }
        Command::Send { source, folder, name, apply } => send(&e, &source, &folder, &name, apply)?,
        Command::Sync { pair, strategy, selection, apply } => {
            e.sync(&pair.session(View::Folders), strategy, selection, apply)?
        }
        Command::Merge { pair, base, output, folders, prefer, apply } => {
            let mut s = pair.session(if folders { View::Folders } else { View::Text });
            s.mode = if folders { Mode::FolderMerge } else { Mode::Merge };
            s.base = base.unwrap_or_default();
            s.output = output;
            e.merge(s, prefer, apply)?;
        }
        operation @ (Command::Snapshot { .. } | Command::Pack { .. }) => {
            let (path, output, snapshot) = match operation {
                Command::Snapshot { path, output } => (path, output, true),
                Command::Pack { path, output } => (path, output, false),
                _ => unreachable!(),
            };
            let expected = if snapshot { "bcsnap" } else { "zip" };
            ensure!(
                extension(&output.to_string_lossy()) == expected,
                "当前操作的输出文件应使用 .{expected} 后缀"
            );
            validate_output(&output)?;
            let store = e.hub.folder(&path, &e.cfg)?;
            let tree = workers(e.cfg.workers)?
                .install(|| single_tree(&store, &Default::default(), e.refresh, &Progress::new()))?;
            let files = tree.into_values().map(|v| (v.path, v.stamp)).collect();
            if snapshot {
                Snapshot { files, created: millis(SystemTime::now()) }.save(&output)?;
            } else {
                pack_zip(&output, &store, &files)?;
            }
            println!("已保存 {}", output.display());
        }
        Command::Diff { left, right, output } => {
            let patch = text::make_patch(&e.load_text(&left)?.text, &e.load_text(&right)?.text);
            if let Some(path) = output {
                validate_output(&path)?;
                atomic_file(&path, patch.as_bytes())?;
            } else {
                print!("{patch}");
            }
        }
        Command::Patch { source, patch, output } => {
            validate_output(&output)?;
            let base = e.load_text(&source)?;
            let result = text::apply_patch(&base.text, &e.load_text(&patch)?.text)?;
            atomic_file(&output, &base.codec.encode(&result)?)?;
        }
        Command::Sessions => {
            for (i, s) in e.cfg.favorites.iter().enumerate() {
                println!("{}\t{}\t{}", i + 1, s.mode.label(), s.label());
            }
        }
        Command::Connections => {
            for p in &e.cfg.profiles {
                println!("@{}\t{}", p.name, p.protocol.name());
            }
        }
        Command::Run { number, strategy, apply, report } => {
            let s = e
                .cfg
                .favorites
                .get(number.checked_sub(1).context("编号从 1 开始")?)
                .context("未找到收藏会话")?;
            if s.mode == Mode::Transfer {
                send(&e, &s.paths[0], &s.paths[1], &s.output, apply)?;
            } else if let Some(dir) = strategy {
                e.sync(s, dir, vec![], apply)?;
            } else {
                e.compare(s, report, false)?;
            }
        }
        Command::Batch { script, apply } => {
            ensure!(fs::metadata(&script)?.len() < 4 * 1024 * 1024, "任务清单过大");
            let steps: Vec<Step> = serde_json::from_slice(&fs::read(script)?)?;
            ensure!(!steps.is_empty() && steps.len() <= 1000, "任务数量应为 1 到 1000");
            for (i, step) in steps.into_iter().enumerate() {
                println!("第 {} 项", i + 1);
                let mut s = Session { paths: [step.left, step.right], ..Default::default() };
                s.options.exclude = step.exclude;
                s.options.include = step.include;
                if step.content {
                    s.options.compare = CompareBy::Content;
                }
                if let Some(d) = step.strategy {
                    e.sync(&s, d, step.only, apply)?;
                } else {
                    e.compare(&s, step.report, false)?;
                }
            }
        }
    }
    Ok(false)
}

fn main() -> ExitCode {
    bucolic::files::run_code_reader();
    match run(Cli::parse()) {
        Ok(true) => ExitCode::from(1),
        Ok(false) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("未完成，{e:#}");
            ExitCode::from(2)
        }
    }
}
