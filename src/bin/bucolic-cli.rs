use anyhow::{Context, Result, bail, ensure};
use bucolic::{
    compare::{Comparison, canonical, single_tree},
    config::{CompareBy, Session, Settings, atomic_file},
    files::{Data, Loaded},
    i18n::Language,
    job::{Progress, workers},
    merge::{Decision, FolderMerge},
    model::{Mode, Side, extension, format_size, millis, validate_key},
    report,
    storage::{Hub, Snapshot, pack_zip},
    sync::{Plan, Strategy, save_file},
    text::{self, Document, MAX_TEXT},
    tr,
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
    about(tr!("cli.about")),
    disable_version_flag = true,
    disable_help_subcommand = true,
    help_template(tr!("cli.help_template"))
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    #[arg(help(tr!("cli.f01")), long, global = true)]
    workers: Option<usize>,
    #[arg(help(tr!("cli.f02")), long, global = true)]
    refresh: bool,
    #[arg(help(tr!("cli.f03")), long, global = true)]
    verify: bool,
}

#[derive(Subcommand)]
enum Command {
    #[command(about(tr!("cli.c01")))]
    Compare {
        #[command(flatten)]
        pair: Pair,
        #[arg(help(tr!("cli.f04")), long, value_enum, default_value = "auto")]
        mode: View,
        #[arg(help(tr!("cli.f05")), long)]
        report: Option<PathBuf>,
        #[arg(help(tr!("cli.f06")), long)]
        differences: bool,
        #[arg(help(tr!("cli.f07")), long)]
        check: bool,
    },
    #[command(about(tr!("cli.c02")))]
    Send {
        source: String,
        folder: String,
        #[arg(long, default_value = "")]
        name: String,
        #[arg(help(tr!("cli.f08")), long)]
        apply: bool,
    },
    #[command(about(tr!("cli.c03")))]
    Sync {
        #[command(flatten)]
        pair: Pair,
        #[arg(long, value_enum)]
        strategy: Direction,
        #[arg(help(tr!("cli.f09")), long = "only")]
        selection: Vec<String>,
        #[arg(help(tr!("cli.f10")), long)]
        apply: bool,
    },
    #[command(about(tr!("cli.c04")))]
    Merge {
        #[command(flatten)]
        pair: Pair,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        output: String,
        #[arg(help(tr!("cli.f11")), long)]
        folders: bool,
        #[arg(help(tr!("cli.f12")), long, value_enum)]
        prefer: Option<Preference>,
        #[arg(help(tr!("cli.f13")), long)]
        apply: bool,
    },
    #[command(about(tr!("cli.c05")))]
    Snapshot { path: String, output: PathBuf },
    #[command(about(tr!("cli.c06")))]
    Pack { path: String, output: PathBuf },
    #[command(about(tr!("cli.c07")))]
    Diff {
        left: String,
        right: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    #[command(about(tr!("cli.c08")))]
    Patch { source: String, patch: String, output: PathBuf },
    #[command(about(tr!("cli.c09")))]
    Sessions,
    #[command(about(tr!("cli.c10")))]
    Run {
        number: usize,
        #[arg(long, value_enum)]
        strategy: Option<Direction>,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        report: Option<PathBuf>,
    },
    #[command(about(tr!("cli.c11")))]
    Batch {
        script: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    #[command(about(tr!("cli.c12")))]
    Connections,
}

#[derive(Args)]
struct Pair {
    #[arg(help(tr!("cli.left")))]
    left: String,
    #[arg(help(tr!("cli.right")))]
    right: String,
    #[arg(help(tr!("cli.f14")), long, value_enum, default_value = "smart")]
    by: By,
    #[arg(help(tr!("cli.f15")), long, default_value = "")]
    include: String,
    #[arg(help(tr!("cli.f16")), long, default_value = "")]
    exclude: String,
    #[arg(help(tr!("cli.f17")), long, default_value = "")]
    pair_left: String,
    #[arg(help(tr!("cli.f18")), long, default_value = "")]
    pair_right: String,
    #[arg(help(tr!("cli.f19")), long)]
    shallow: bool,
    #[arg(help(tr!("cli.f20")), long)]
    case_sensitive: bool,
    #[arg(help(tr!("cli.f21")), long)]
    ignore_spaces: bool,
    #[arg(help(tr!("cli.f22")), long)]
    ignore_case: bool,
    #[arg(help(tr!("cli.f23")), long)]
    ignore_blank: bool,
    #[arg(help(tr!("cli.f24")), long)]
    ignore_eol: bool,
    #[arg(help(tr!("cli.f25")), long)]
    ignore_comments: bool,
    #[arg(help(tr!("cli.f26")), long, default_value = "")]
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
            println!("{}", tr!("cli.folders_stats", sum.fetched, sum.cached, sum.elapsed_ms));
            for r in cmp.rows.iter().filter(|r| r.status.different()) {
                println!("{}\t{}\t{}", r.status_label(), r.display_path(), r.detail);
            }
            if let Some(path) = report {
                report::folders(&cmp, diffs).save(&path, &job)?;
            }
            ensure!(sum.errors == 0, tr!("cli.some_uncompared"));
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
        println!("{}", tr!("cli.difference_count", result.comparison_label(), n));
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
        ensure!(s.mode.folder(), tr!("cli.sync_needs_folders"));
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
                .with_context(|| tr!("cli.not_in_results", key))?;
            chosen.insert(i);
        }
        let plan = Plan::build(&cmp, direction.strategy(), &chosen)?;
        println!("{}    {}", plan.strategy.label(), plan.summary());
        for item in &plan.operations {
            println!("{}", item.description());
        }
        for (i, why) in &plan.skipped {
            println!("{}", tr!("cli.skipped_line", cmp.rows[*i].path, why));
        }
        if apply {
            let out = plan.run(&cmp, &self.cfg, &Progress::new())?;
            out.apply(&mut cmp);
            println!("{}", out.summary());
            for (_, err) in &out.errors {
                eprintln!("{err}");
            }
            ensure!(out.errors.is_empty() && !out.cancelled, tr!("cli.some_unfinished"));
        } else {
            println!("{}", tr!("cli.preview_only"));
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
                    println!("{}", tr!("cli.conflict_line", row.path, reason));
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
                ensure!(errors.is_empty(), tr!("cli.merge_errors", errors.len()));
            }
        } else {
            let content = Loaded::open(&self.hub, &session, &self.cfg, &job)?;
            let Data::Text(t) = content.data else {
                bail!(tr!("cli.need_text_file"));
            };
            let (output, n) = if let Some(base) = t.base {
                text::auto_merge(&base.text, &t.docs[0].text, &t.docs[1].text)
            } else {
                ensure!(prefer.is_some() || t.diff.hunks.is_empty(), tr!("cli.need_prefer"));
                let which = if matches!(prefer, Some(Preference::Right)) { 1 } else { 0 };
                (t.docs[which].text.to_string(), 0)
            };
            let output = if n > 0 {
                let choice = match prefer {
                    Some(Preference::Left) => text::Choice::Left,
                    Some(Preference::Right) => text::Choice::Right,
                    None => bail!(tr!("cli.conflicts_unresolved", n)),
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
                ensure!(!self.hub.file(source, &self.cfg)?.same_as(&target), tr!("cli.separate_output"));
            }
            let old = target.stat()?;
            let data = t.docs[0].codec.encode(&output)?;
            println!(
                "{}",
                tr!(
                    "cli.wrote_file",
                    if old.is_some() { tr!("common.overwrite") } else { tr!("common.create_new") },
                    session.output,
                    format_size(data.len() as u64)
                )
            );
            if apply {
                save_file(&target, data, old.as_ref(), &self.cfg, &job)?;
            }
        }
        if !apply {
            println!("{}", tr!("cli.preview_only_merge"));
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
        "{}",
        tr!(
            "cli.send_line",
            if transfer.old.is_some() { tr!("common.overwrite") } else { tr!("common.add_new") },
            transfer.from.path(),
            transfer.to.path(),
            format_size(transfer.source.size)
        )
    );
    if apply {
        transfer.run(&engine.cfg, &Progress::new())?;
        println!("{}", tr!("cli.send_done", start.elapsed().as_millis()));
    } else {
        println!("{}", tr!("cli.preview_only_send"));
    }
    Ok(())
}

fn validate_output(path: &Path) -> Result<()> {
    ensure!(!path.try_exists()?, tr!("cli.output_exists", path.display()));
    Ok(())
}

fn run(cli: Cli) -> Result<bool> {
    let mut cfg = Settings::load()?;
    if let Some(n) = cli.workers {
        ensure!((1..=32).contains(&n), tr!("cli.workers_range"));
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
            ensure!(extension(&output.to_string_lossy()) == expected, tr!("cli.output_extension", expected));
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
            println!("{}", tr!("cli.saved", output.display()));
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
                .get(number.checked_sub(1).context(tr!("cli.number_from_one"))?)
                .context(tr!("cli.favorite_missing"))?;
            if s.mode == Mode::Transfer {
                send(&e, &s.paths[0], &s.paths[1], &s.output, apply)?;
            } else if let Some(dir) = strategy {
                e.sync(s, dir, vec![], apply)?;
            } else {
                e.compare(s, report, false)?;
            }
        }
        Command::Batch { script, apply } => {
            ensure!(fs::metadata(&script)?.len() < 4 * 1024 * 1024, tr!("cli.script_too_large"));
            let steps: Vec<Step> = serde_json::from_slice(&fs::read(script)?)?;
            ensure!(!steps.is_empty() && steps.len() <= 1000, tr!("cli.step_count"));
            for (i, step) in steps.into_iter().enumerate() {
                println!("{}", tr!("cli.step", i + 1));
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
    // 命令行与桌面程序共用设置里的语言，帮助文字和提示都按它显示。
    bucolic::i18n::set_language(Settings::load().map_or(Language::System, |s| s.language).resolve());
    match run(Cli::parse()) {
        Ok(true) => ExitCode::from(1),
        Ok(false) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", tr!("cli.failed", e));
            ExitCode::from(2)
        }
    }
}
