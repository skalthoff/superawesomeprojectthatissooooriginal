//! Multi-part movies (`cd1`/`cd2`, `part1`/`part2`). Ported from
//! `StackResolver` and `FileStackRule`.

use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::{collate, extensions, re};

/// A group of files (or folders) that together make one video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStack {
    pub name: String,
    pub files: Vec<String>,
    pub is_directory: bool,
}

impl FileStack {
    /// Whether `file` is one of this stack's parts.
    #[must_use]
    pub fn contains_file(&self, file: &str, is_directory: bool) -> bool {
        !file.is_empty()
            && self.is_directory == is_directory
            && self.files.iter().any(|f| f.eq_ignore_ascii_case(file))
    }
}

struct Rule {
    regex: Regex,
    is_numerical: bool,
}

static RULES: LazyLock<[Rule; 2]> = LazyLock::new(|| {
    [
        Rule {
            regex: re(
                r"(?i)^(?<filename>.*?)(?:(?<=[\]\)\}])|[ _.-]+)[\(\[]?(?<parttype>cd|dvd|part|pt|dis[ck])[ _.-]*(?<number>[0-9]+)[\)\]]?(?:\.[^.]+)?$",
            ),
            is_numerical: true,
        },
        Rule {
            regex: re(
                r"(?i)^(?<filename>.*?)(?:(?<=[\]\)\}])|[ _.-]+)[\(\[]?(?<parttype>cd|dvd|part|pt|dis[ck])[ _.-]*(?<number>[a-d])[\)\]]?(?:\.[^.]+)?$",
            ),
            is_numerical: false,
        },
    ]
});

struct Pending<'a> {
    is_directory: bool,
    is_numerical: bool,
    part_type: String,
    /// (part number, full path), in insertion order.
    parts: Vec<(String, &'a str)>,
}

/// Group video files into stacks. Only groups of two or more are returned.
#[must_use]
pub fn resolve_files(files: &[&str]) -> Vec<FileStack> {
    resolve(&files.iter().map(|f| (*f, false)).collect::<Vec<_>>())
}

/// Group folders (e.g. `Movie CD1/`, `Movie CD2/`) into stacks.
#[must_use]
pub fn resolve_directories(dirs: &[&str]) -> Vec<FileStack> {
    resolve(&dirs.iter().map(|d| (*d, true)).collect::<Vec<_>>())
}

/// Group entries, each `(path, is_directory)`, into stacks.
#[must_use]
pub fn resolve(entries: &[(&str, bool)]) -> Vec<FileStack> {
    let mut candidates: Vec<(&str, bool)> = entries
        .iter()
        .copied()
        .filter(|(p, is_dir)| *is_dir || extensions::is_video(p))
        .collect();
    candidates.sort_by(|a, b| collate::compare(a.0, b.0));

    let mut stacks: Vec<(String, Pending<'_>)> = Vec::new();
    for (path, is_directory) in candidates {
        let name = crate::file_name(path);
        for rule in RULES.iter() {
            let Ok(Some(c)) = rule.regex.captures(name) else {
                continue;
            };
            let stack_name = c.name("filename").map_or("", |m| m.as_str()).to_owned();
            let part_type = c
                .name("parttype")
                .map_or_else(|| "unknown".to_owned(), |m| m.as_str().to_owned());
            let number = c.name("number").map_or("", |m| m.as_str()).to_owned();

            let idx = match stacks.iter().position(|(n, _)| *n == stack_name) {
                Some(i) => i,
                None => {
                    stacks.push((
                        stack_name,
                        Pending {
                            is_directory,
                            is_numerical: rule.is_numerical,
                            part_type: part_type.clone(),
                            parts: Vec::new(),
                        },
                    ));
                    stacks.len() - 1
                }
            };
            let stack = &mut stacks[idx].1;
            if !stack.parts.is_empty() {
                if stack.is_directory != is_directory
                    || !stack.part_type.eq_ignore_ascii_case(&part_type)
                    || stack
                        .parts
                        .iter()
                        .any(|(n, _)| n.eq_ignore_ascii_case(&number))
                {
                    continue;
                }
                if rule.is_numerical != stack.is_numerical {
                    break;
                }
            }
            stack.parts.push((number, path));
            break;
        }
    }

    stacks
        .into_iter()
        .filter(|(_, s)| s.parts.len() >= 2)
        .map(|(name, mut s)| {
            // Play order is part order. Upstream keeps path order, which
            // puts `part10` before `part2`.
            if s.is_numerical {
                s.parts
                    .sort_by_key(|(n, _)| n.parse::<u64>().unwrap_or(u64::MAX));
            } else {
                s.parts.sort_by_key(|(n, _)| n.to_ascii_lowercase());
            }
            (name, s)
        })
        .map(|(name, s)| FileStack {
            name,
            is_directory: s.is_directory,
            files: s.parts.into_iter().map(|(_, p)| p.to_owned()).collect(),
        })
        .collect()
}
