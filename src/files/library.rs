//! 库中的成员名称只用于展示。按名称对齐，保留同名成员，不跟随外部文件引用。
use super::info::Properties;
use crate::model::digest;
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
    ensure!(bytes.len() <= 16 * 1024, "库中的名称过长");
    let name = String::from_utf8_lossy(bytes);
    Ok(name.chars().flat_map(char::escape_debug).collect())
}

impl Catalog {
    fn add(&mut self, key: String, value: String) -> Result<()> {
        self.entries += 1;
        self.text_size += key.len() + value.len();
        ensure!(
            self.entries <= 150_000 && self.text_size <= 32 * 1024 * 1024,
            "库中的项目过多，请改用十六进制比较"
        );
        self.rows.entry(key).or_default().push(value);
        Ok(())
    }

    fn arch(&mut self, arch: Architecture) -> String {
        let name = match arch {
            Architecture::X86_64 => "x64".into(),
            Architecture::I386 => "x86".into(),
            Architecture::Aarch64 => "ARM64".into(),
            Architecture::Unknown => "未知".into(),
            _ => format!("{arch:?}"),
        };
        self.architectures.insert(name.clone());
        name
    }

    fn member(&mut self, name: &str, bytes: &[u8], in_archive: bool) -> Result<()> {
        if matches!(FileKind::parse(bytes), Ok(FileKind::CoffImport)) {
            let entry = ImportFile::parse(bytes).context("导入库条目不完整")?;
            let arch = self.arch(entry.architecture());
            let kind = match entry.import_type() {
                ImportType::Code => "导入函数",
                ImportType::Data => "导入数据",
                ImportType::Const => "导入常量",
            };
            let target = match entry.import() {
                ImportName::Name(n) => label(n)?,
                ImportName::Ordinal(n) => format!("序号 {n}"),
            };
            self.imports += 1;
            return self.add(
                format!("{kind} · {}", label(entry.symbol())?),
                format!("{} · {target} · {arch}", label(entry.dll())?),
            );
        }
        let file = object::File::parse(bytes);
        let Ok(file) = file else {
            ensure!(in_archive, "无法识别目标文件，请改用十六进制比较");
            return self.add(
                format!("成员 · {name}"),
                format!("未解析 · {} 字节 · {}", bytes.len(), &digest(bytes)[..16]),
            );
        };
        let arch = self.arch(file.architecture());
        let format = format!("{:?} · {arch}", file.format());
        if in_archive {
            self.add(
                format!("成员 · {name}"),
                format!("{format} · {} 字节 · {}", bytes.len(), &digest(bytes)[..16]),
            )?;
        } else {
            self.add("文件格式".into(), format)?;
        }
        let mut functions = Vec::new();
        for symbol in file.symbols() {
            if !symbol.is_definition() {
                continue;
            }
            if symbol.kind() == SymbolKind::Text {
                if let Some(index) = symbol.section_index() {
                    ensure!(functions.len() < 150_000, "目标文件中的函数过多");
                    functions.push((index.0, symbol.address(), symbol));
                }
            } else if symbol.is_global() && matches!(symbol.kind(), SymbolKind::Data | SymbolKind::Tls) {
                self.add(format!("公开数据 · {}", label(symbol.name_bytes()?)?), name.to_owned())?;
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
                ensure!(self.code_size <= 768 * 1024 * 1024, "函数代码范围重叠过多");
                value = format!("{size} 字节 · {} · {name}", &digest(code)[..16]);
            }
            self.functions += 1;
            self.add(format!("函数 · {}", label(symbol.name_bytes()?)?), value)?;
        }
        Ok(())
    }
}

pub(super) fn describe(bytes: &[u8], props: &mut Properties) -> Result<()> {
    let mut catalog = Catalog::default();
    let kind = if matches!(FileKind::parse(bytes), Ok(FileKind::Archive)) {
        let archive = ArchiveFile::parse(bytes).context("无法读取库文件")?;
        ensure!(!archive.is_thin(), "库只记录了外部文件位置，无法比较其内容");
        let mut count = 0;
        for member in archive.members() {
            let member = member.context("库成员不完整")?;
            count += 1;
            catalog.member(&label(member.name())?, member.data(bytes)?, true)?;
        }
        props.insert("成员数量".into(), count.to_string());
        if catalog.imports > 0 { "含 DLL 导入项的库" } else { "静态库" }
    } else {
        catalog.member("当前文件", bytes, false)?;
        "目标文件"
    };
    props.insert("程序类型".into(), kind.into());
    props.insert("已识别函数".into(), catalog.functions.to_string());
    props.insert("导入项数量".into(), catalog.imports.to_string());
    if !catalog.architectures.is_empty() {
        props.insert("处理器架构".into(), catalog.architectures.into_iter().collect::<Vec<_>>().join("、"));
    }
    for (key, mut values) in catalog.rows {
        values.sort_unstable();
        props.insert(key, values.join(" / "));
    }
    Ok(())
}
