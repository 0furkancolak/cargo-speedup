//! Swaps the metadata inside an .rlib, which is an `ar` archive.
//!
//! Archives start with a table that says which member defines which symbol, by
//! position. Swapping a member moves those after it, so the table is adjusted.
//! There are three kinds: GNU (Linux, windows-gnu), COFF (windows-msvc; a GNU
//! table plus a second one), and BSD (Apple).

use anyhow::{Context, Result, bail};

const MAGIC: &[u8] = b"!<arch>\n";
const HEADER: usize = 60;
const RMETA: &[u8] = b"lib.rmeta";

struct Member<'a> {
    start: usize,
    /// Where the content starts, after the header and a BSD name.
    body: usize,
    end: usize,
    name: &'a [u8],
}

fn members(ar: &[u8]) -> Result<Vec<Member<'_>>> {
    if !ar.starts_with(MAGIC) {
        bail!("not an ar archive");
    }
    let number = |b: &[u8]| -> Result<usize> { Ok(std::str::from_utf8(b)?.trim().parse()?) };
    let mut out = Vec::new();
    let mut at = MAGIC.len();
    while at < ar.len() {
        let head = ar.get(at..at + HEADER).context("truncated ar header")?;
        let size = number(&head[48..58])?;
        let mut body = at + HEADER;
        let data = ar.get(body..body + size).context("truncated ar member")?;
        let mut name = head[..16].trim_ascii_end();
        if let Some(len) = name.strip_prefix(b"#1/") {
            // BSD: the name is at the start of the content, padded with zeros.
            let len = number(len)?;
            name = data.get(..len).context("truncated ar name")?;
            name = &name[..name.iter().position(|b| *b == 0).unwrap_or(len)];
            body += len;
        } else if name.len() > 1 && !name.starts_with(b"/") {
            name = name.strip_suffix(b"/").unwrap_or(name);
        }
        let end = (at + HEADER + size + size % 2).min(ar.len());
        out.push(Member {
            start: at,
            body,
            end,
            name,
        });
        at = end;
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum Endian {
    Big,
    Little,
}

fn word(ar: &[u8], at: usize, e: Endian) -> Result<usize> {
    let b = ar
        .get(at..at + 4)
        .context("truncated symbol table")?
        .try_into()?;
    Ok(match e {
        Endian::Big => u32::from_be_bytes(b),
        Endian::Little => u32::from_le_bytes(b),
    } as usize)
}

/// Where in the archive member positions are written down.
fn positions(ar: &[u8], members: &[Member]) -> Result<Vec<(usize, Endian)>> {
    use Endian::*;
    let mut out = Vec::new();
    let mut tables = 0;
    for m in members {
        match m.name {
            b"/" => {
                tables += 1;
                // The first is GNU's; COFF adds a second in the other byte order.
                let e = if tables == 1 { Big } else { Little };
                let count = word(ar, m.body, e)?;
                out.extend((1..=count).map(|i| (m.body + i * 4, e)));
            }
            b"__.SYMDEF" | b"__.SYMDEF SORTED" => {
                // Pairs of (position of the name, position of the member).
                let bytes = word(ar, m.body, Little)?;
                out.extend((0..bytes / 8).map(|i| (m.body + 8 + i * 8, Little)));
            }
            n if n.starts_with(b"__.SYMDEF") || (n.starts_with(b"/") && is_special(n)) => {
                bail!("unsupported kind of archive");
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Tables that we do not know, such as `/SYM64/` or `/<ECSYMBOLS>/`. The table of
/// long names is `//`, and `/123` is a name in it.
fn is_special(name: &[u8]) -> bool {
    name != b"//" && !name[1..].iter().all(u8::is_ascii_digit)
}

fn find_metadata<'a, 'm>(members: &'m [Member<'a>]) -> Result<&'m Member<'a>> {
    members
        .iter()
        .find(|m| m.name == RMETA)
        .context("no lib.rmeta in archive")
}

/// Whether `with_metadata_of` understands this archive.
pub fn supported(ar: &[u8]) -> bool {
    members(ar).is_ok_and(|m| find_metadata(&m).is_ok() && positions(ar, &m).is_ok())
}

/// `new` with its metadata replaced by that of `old`.
pub fn with_metadata_of(new: &[u8], old: &[u8]) -> Result<Vec<u8>> {
    let (old_members, new_members) = (members(old)?, members(new)?);
    let (from, to) = (find_metadata(&old_members)?, find_metadata(&new_members)?);
    let replacement = &old[from.start..from.end];

    let mut out = Vec::with_capacity(new.len() + replacement.len());
    out.extend_from_slice(&new[..to.start]);
    out.extend_from_slice(replacement);
    out.extend_from_slice(&new[to.end..]);

    for (at, e) in positions(new, &new_members)? {
        if at > to.start {
            bail!("symbol table is not at the front");
        }
        let member = word(new, at, e)?;
        if member > to.start {
            let moved = u32::try_from(member - (to.end - to.start) + replacement.len())?;
            out[at..at + 4].copy_from_slice(&match e {
                Endian::Big => moved.to_be_bytes(),
                Endian::Little => moved.to_le_bytes(),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Name and content of every member that a symbol table points to.
    fn targets(ar: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let members = members(ar).unwrap();
        let positions = positions(ar, &members).unwrap();
        assert!(!positions.is_empty(), "no symbols");
        positions
            .iter()
            .map(|(at, e)| {
                let pos = word(ar, *at, *e).unwrap();
                let m = members
                    .iter()
                    .find(|m| m.start == pos)
                    .expect("points to no member");
                // COFF lists the metadata as well, which is meant to change.
                let content = if m.name == RMETA {
                    &[][..]
                } else {
                    &ar[m.body..m.end]
                };
                (m.name.to_vec(), content.to_vec())
            })
            .collect()
    }

    fn metadata(ar: &[u8]) -> Vec<u8> {
        let members = members(ar).unwrap();
        let m = find_metadata(&members).unwrap();
        ar[m.start..m.end].to_vec()
    }

    /// Real archives from rustc, for this machine and for every target named in
    /// `SPEEDUP_TEST_TARGETS`. Compiling a library needs no linker.
    #[test]
    fn swaps_metadata_in_archives_made_by_rustc() {
        let dir = std::env::temp_dir().join(format!("speedup-rlib-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("a.rs");
        let build = |target: &str, text: &str| {
            std::fs::write(&source, text).unwrap();
            let out = dir.join("liba.rlib");
            let mut cmd = Command::new("rustc");
            cmd.args(["--crate-type=rlib", "--crate-name=a", "-g", "-o"])
                .arg(&out)
                .arg(&source);
            if !target.is_empty() {
                cmd.arg(format!("--target={target}"));
            }
            assert!(cmd.status().unwrap().success());
            std::fs::read(out).unwrap()
        };
        let more = std::env::var("SPEEDUP_TEST_TARGETS").unwrap_or_default();
        for target in std::iter::once("").chain(more.split_whitespace()) {
            let short = build(target, "pub fn f() -> u32 { 1 }");
            let long = build(
                target,
                "/// Much longer metadata, by hundreds of bytes.\npub struct S { pub a: u8, pub \
                 b: Vec<String> }\npub mod m { pub fn g(s: super::S) -> usize { s.b.len() } }\n\
                 pub fn f() -> u32 { 2 }",
            );
            assert_ne!(metadata(&short).len(), metadata(&long).len());
            for (new, old) in [(&short, &long), (&long, &short)] {
                assert!(supported(new), "{target}");
                let merged = with_metadata_of(new, old).unwrap();
                assert_eq!(metadata(&merged), metadata(old), "{target}");
                assert_eq!(targets(&merged), targets(new), "{target}");
                assert_eq!(&with_metadata_of(&merged, new).unwrap(), new, "{target}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unknown_archives_are_refused() {
        let member = |name: &str| format!("{name:<48}{:<10}`\n1234", 4).into_bytes();
        let archive = |table: &str| [MAGIC, &member(table), &member("lib.rmeta/")].concat();
        assert!(supported(&archive("/12")));
        assert!(!supported(&archive("/SYM64/")));
        assert!(!supported(&archive("/<ECSYMBOLS>/")));
        assert!(!supported(&archive("__.SYMDEF_64")));
        assert!(!supported(MAGIC));
        assert!(!supported(b"something else"));
    }
}
