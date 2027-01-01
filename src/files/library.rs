//! 库中的成员名称只用于展示。按名称对齐，保留同名成员，不跟随外部文件引用。
use super::info::Properties;
use crate::model::digest;
use crate::tr;
use anyhow::{Context, Result, ensure};
use object::{
    Architecture, FileKind, Object, ObjectSection, ObjectSymbol, SymbolKind,
    read::{
        archive::ArchiveFile,
        coff::{ImportFile, ImportName, ImportType},
    },
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Catalog {
    rows: BTreeMap<String, Vec<String>>,
    architectures: BTreeSet<String>,
    imports: usize,
    functions: usize,
    entries: usize,
    text_size: usize,
    code_size: u64,
}

fn label(bytes: &[u8]) -> Result<String> {
    ensure!(bytes.len() <= 16 * 1024, tr!("library.name_too_long"));
    let name = String::from_utf8_lossy(bytes);
    Ok(name.chars().flat_map(char::escape_debug).collect())
}

impl Catalog {
    fn add(&mut self, key: String, value: String) -> Result<()> {
        self.entries += 1;
        self.text_size += key.len() + value.len();
        ensure!(self.entries <= 150_000 && self.text_size <= 32 * 1024 * 1024, tr!("library.too_many_items"));
        self.rows.entry(key).or_default().push(value);
        Ok(())
    }

    fn arch(&mut self, arch: Architecture) -> String {
        let name = match arch {
            Architecture::X86_64 => "x64".into(),
            Architecture::I386 => "x86".into(),
            Architecture::Aarch64 => "ARM64".into(),
            Architecture::Unknown => tr!("common.unknown").into(),
            _ => format!("{arch:?}"),
        };
        self.architectures.insert(name.clone());
        name
    }

    fn member(&mut self, name: &str, bytes: &[u8], in_archive: bool) -> Result<()> {
        if matches!(FileKind::parse(bytes), Ok(FileKind::CoffImport)) {
            let entry = ImportFile::parse(bytes).context(tr!("library.incomplete_entry"))?;
            let arch = self.arch(entry.architecture());
            let kind = match entry.import_type() {
                ImportType::Code => tr!("library.import_code"),
                ImportType::Data => tr!("library.import_data"),
                ImportType::Const => tr!("library.import_const"),
            };
            let target = match entry.import() {
                ImportName::Name(n) => label(n)?,
                ImportName::Ordinal(n) => tr!("library.ordinal", n),
            };
            self.imports += 1;
            return self.add(
                format!("{kind} · {}", label(entry.symbol())?),
                format!("{} · {target} · {arch}", label(entry.dll())?),
            );
        }
        let file = object::File::parse(bytes);
        let Ok(file) = file else {
            ensure!(in_archive, tr!("library.unrecognized_target"));
            return self.add(
                tr!("library.member", name),
                tr!("library.unresolved", bytes.len(), &digest(bytes)[..16]),
            );
        };
        let arch = self.arch(file.architecture());
        let format = format!("{:?} · {arch}", file.format());
        if in_archive {
            self.add(
                tr!("library.member", name),
                tr!("library.formatted", format, bytes.len(), &digest(bytes)[..16]),
            )?;
        } else {
            self.add(tr!("info.file_format").into(), format)?;
        }
        let mut functions = Vec::new();
        for symbol in file.symbols() {
            if !symbol.is_definition() {
                continue;
            }
            if symbol.kind() == SymbolKind::Text {
                if let Some(index) = symbol.section_index() {
                    ensure!(functions.len() < 150_000, tr!("library.too_many_functions"));
                    functions.push((index.0, symbol.address(), symbol));
                }
            } else if symbol.is_global() && matches!(symbol.kind(), SymbolKind::Data | SymbolKind::Tls) {
                self.add(tr!("library.public_data", label(symbol.name_bytes()?)?), name.to_owned())?;
            }
        }
        // 部分目标文件不记录函数长度，此时按同一区段中下一个函数的起点划分。
        functions.sort_unstable_by_key(|(section, start, _)| (*section, *start));
        let mut next = None;
        for (index, start, symbol) in functions.into_iter().rev() {
            let section = file.section_by_index(object::SectionIndex(index))?;
            let end = section.address().saturating_add(section.size());
            let stop = match next {
                Some((other, address)) if other == index && address > start => address,
                _ => end,
            };
            next = Some((index, start));
            let size = if symbol.size() == 0 { stop.saturating_sub(start) } else { symbol.size() };
            let mut value = name.to_owned();
            if size > 0
                && let Some(code) = section.data_range(start, size)?
            {
                self.code_size += code.len() as u64;
                ensure!(self.code_size <= 768 * 1024 * 1024, tr!("library.overlapping_code"));
                value = tr!("library.code", size, &digest(code)[..16], name);
            }
            self.functions += 1;
            self.add(tr!("library.function", label(symbol.name_bytes()?)?), value)?;
        }
        Ok(())
    }
}

pub(super) fn describe(bytes: &[u8], props: &mut Properties) -> Result<()> {
    let mut catalog = Catalog::default();
    let kind = if matches!(FileKind::parse(bytes), Ok(FileKind::Archive)) {
        let archive = ArchiveFile::parse(bytes).context(tr!("library.unreadable"))?;
        ensure!(!archive.is_thin(), tr!("library.thin"));
        let mut count = 0;
        for member in archive.members() {
            let member = member.context(tr!("library.member_incomplete"))?;
            count += 1;
            catalog.member(&label(member.name())?, member.data(bytes)?, true)?;
        }
        props.insert(tr!("library.member_count").into(), count.to_string());
        if catalog.imports > 0 { tr!("library.import_library") } else { tr!("library.static_library") }
    } else {
        catalog.member(tr!("library.current_file"), bytes, false)?;
        tr!("common.target_file")
    };
    props.insert(tr!("info.app_type").into(), kind.into());
    props.insert(tr!("library.function_count").into(), catalog.functions.to_string());
    props.insert(tr!("library.import_count").into(), catalog.imports.to_string());
    if !catalog.architectures.is_empty() {
        props.insert(
            tr!("info.arch").into(),
            catalog.architectures.into_iter().collect::<Vec<_>>().join(tr!("common.list_separator")),
        );
    }
    for (key, mut values) in catalog.rows {
        values.sort_unstable();
        props.insert(key, values.join(" / "));
    }
    Ok(())
}
