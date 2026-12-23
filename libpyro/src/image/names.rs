//! Names for the ISO 9660 and Joliet trees. Rock Ridge keeps the originals.

use std::collections::HashSet;

/// Longest base plus extension of an ISO 9660 level 2 file name.
const ISO_FILE: usize = 30;
const ISO_DIR: usize = 31;
/// UTF-16 units. Joliet allows 64; common readers accept 103.
const JOLIET: usize = 103;

/// Cuts `name` to fit `limit` units, keeping a short extension, with `suffix`
/// between the base and the extension.
fn fit(name: &[char], suffix: &str, limit: usize, width: impl Fn(char) -> usize) -> String {
    let size = |s: &[char]| s.iter().map(|&c| width(c)).sum::<usize>();
    let dot = name
        .iter()
        .rposition(|&c| c == '.')
        .filter(|&d| d > 0 && size(&name[d..]) <= 16);
    let (base, ext) = name.split_at(dot.unwrap_or(name.len()));
    let room = limit.saturating_sub(size(ext) + suffix.len());
    let mut used = 0;
    let mut out: String = base
        .iter()
        .take_while(|&&c| {
            used += width(c);
            used <= room
        })
        .collect();
    out.push_str(suffix);
    out.extend(ext);
    out
}

/// Makes a name unique among its siblings by numbering clashes.
fn unique(taken: &mut HashSet<String>, make: impl Fn(&str) -> String) -> String {
    let mut name = make("");
    let mut n = 1;
    while !taken.insert(name.to_uppercase()) {
        name = make(&format!("_{n}"));
        n += 1;
    }
    name
}

/// One dot separates a file name from its extension; directories have none.
/// A file name always has its dot, which does not count towards the limit.
fn keep_one_dot(chars: &mut Vec<char>, directory: bool) {
    let keep = chars.iter().rposition(|&c| c == '.').filter(|_| !directory);
    for (i, c) in chars.iter_mut().enumerate() {
        if *c == '.' && Some(i) != keep {
            *c = '_';
        }
    }
    if !directory && keep.is_none() {
        chars.push('.');
    }
}

/// ISO 9660 level 2 identifier, without the `;1` of files.
pub(super) fn iso(taken: &mut HashSet<String>, name: &[u8], directory: bool) -> String {
    let mut chars: Vec<char> = String::from_utf8_lossy(name)
        .chars()
        .map(|c| match c.to_ascii_uppercase() {
            c @ ('A'..='Z' | '0'..='9' | '_' | '.') => c,
            _ => '_',
        })
        .collect();
    keep_one_dot(&mut chars, directory);
    let limit = if directory { ISO_DIR } else { ISO_FILE + 1 };
    unique(taken, |suffix| fit(&chars, suffix, limit, |_| 1))
}

pub(super) fn joliet(taken: &mut HashSet<String>, name: &[u8]) -> String {
    let chars: Vec<char> = String::from_utf8_lossy(name)
        .chars()
        .map(|c| match c {
            '*' | '/' | ':' | ';' | '?' | '\\' => '_',
            c if c < ' ' => '_',
            c => c,
        })
        .collect();
    unique(taken, |suffix| fit(&chars, suffix, JOLIET, char::len_utf16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_names_are_mapped_and_numbered() {
        let mut t = HashSet::new();
        assert_eq!(iso(&mut t, b"Read me.tar.gz", false), "READ_ME_TAR.GZ");
        assert_eq!(iso(&mut t, b"read me.tar.gz", false), "READ_ME_TAR_1.GZ");
        assert_eq!(iso(&mut t, b"Makefile", false), "MAKEFILE.");
        assert_eq!(iso(&mut t, b".config.d", true), "_CONFIG_D");
        let long = iso(&mut t, "a".repeat(60).as_bytes(), false);
        assert_eq!(long.len(), 31);
    }

    #[test]
    fn joliet_cuts_but_keeps_extension() {
        let mut t = HashSet::new();
        let name = format!("{}.flac", "é".repeat(200));
        let out = joliet(&mut t, name.as_bytes());
        assert_eq!(out.encode_utf16().count(), 103);
        assert!(out.ends_with(".flac"));
    }

    #[test]
    fn long_names_without_an_extension_stay_unique() {
        let mut t = HashSet::new();
        let name = "a".repeat(60);
        let all: Vec<String> = (0..12)
            .map(|_| iso(&mut t, name.as_bytes(), false))
            .collect();
        assert!(
            all.iter().all(|n| n.len() == 31 && n.ends_with('.')),
            "{all:?}"
        );
        assert_eq!(all[11], format!("{}_11.", "A".repeat(27)));
    }

    #[test]
    fn only_short_extensions_are_kept() {
        let mut t = HashSet::new();
        let keeps = joliet(
            &mut t,
            format!("{}.{}", "a".repeat(200), "e".repeat(15)).as_bytes(),
        );
        assert!(keeps.ends_with(".eeeeeeeeeeeeeee"), "{keeps}");
        let drops = joliet(
            &mut t,
            format!("{}.{}", "b".repeat(200), "e".repeat(16)).as_bytes(),
        );
        assert_eq!(drops, "b".repeat(103));
        let hidden = joliet(&mut t, format!(".{}", "c".repeat(200)).as_bytes());
        assert_eq!(hidden.len(), 103);
        assert!(hidden.starts_with(".c"));
    }
}
