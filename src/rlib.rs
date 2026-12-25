//! Swaps the metadata inside an .rlib (a GNU `ar` archive).

use anyhow::{Context, Result, bail};

const MAGIC: &[u8] = b"!<arch>\n";
const HEADER: usize = 60;

struct Member<'a> {
    start: usize,
    end: usize,
    name: &'a [u8],
    data: &'a [u8],
}

fn members(ar: &[u8]) -> Result<Vec<Member<'_>>> {
    if !ar.starts_with(MAGIC) {
        bail!("not an ar archive");
    }
    let mut out = Vec::new();
    let mut at = MAGIC.len();
    while at < ar.len() {
        let head = ar.get(at..at + HEADER).context("truncated ar header")?;
        let size: usize = std::str::from_utf8(&head[48..58])?.trim().parse()?;
        let body = at + HEADER;
        let end = body + size + size % 2;
        out.push(Member {
            start: at,
            end: end.min(ar.len()),
            name: head[..16].trim_ascii_end(),
            data: ar.get(body..body + size).context("truncated ar member")?,
        });
        at = end;
    }
    Ok(out)
}

const RMETA: &[u8] = b"lib.rmeta/";

/// `new` with its metadata replaced by that of `old`.
pub fn with_metadata_of(new: &[u8], old: &[u8]) -> Result<Vec<u8>> {
    let find = |ar| -> Result<Member<'_>> {
        members(ar)?
            .into_iter()
            .find(|m| m.name == RMETA)
            .context("no lib.rmeta in archive")
    };
    let (from, to) = (find(old)?, find(new)?);
    let replacement = &old[from.start..from.end];
    let shift = replacement.len() as i64 - (to.end - to.start) as i64;

    let mut out = Vec::with_capacity(new.len() + replacement.len());
    out.extend_from_slice(&new[..to.start]);
    out.extend_from_slice(replacement);
    out.extend_from_slice(&new[to.end..]);

    // The symbol table stores the position of each symbol's member.
    for m in members(new)? {
        if m.name == b"/SYM64/" || m.name.starts_with(b"__.SYMDEF") || m.name.starts_with(b"#1/") {
            bail!("unsupported kind of archive");
        }
        if m.name != b"/" {
            continue;
        }
        if m.start > to.start {
            bail!("symbol table is not at the front");
        }
        let word = |i: usize| -> Result<u32> {
            let b = m
                .data
                .get(i * 4..i * 4 + 4)
                .context("truncated symbol table")?;
            Ok(u32::from_be_bytes(b.try_into()?))
        };
        for i in 1..=word(0)? as usize {
            let pos = word(i)?;
            if pos as usize > to.start {
                let at = m.start + HEADER + i * 4;
                let moved = u32::try_from(pos as i64 + shift)?;
                out[at..at + 4].copy_from_slice(&moved.to_be_bytes());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(name: &str, data: &[u8]) -> Vec<u8> {
        let mut m = format!(
            "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
            0,
            0,
            0,
            644,
            data.len()
        )
        .into_bytes();
        m.extend(data);
        if data.len() % 2 == 1 {
            m.push(b'\n');
        }
        m
    }

    /// One symbol, `f`, defined in `a.o`.
    fn archive(meta: &[u8]) -> Vec<u8> {
        let meta = member("lib.rmeta/", meta);
        let at = MAGIC.len() + HEADER + 10 + meta.len();
        let table = [&1u32.to_be_bytes()[..], &(at as u32).to_be_bytes(), b"f\0"].concat();
        [MAGIC, &member("/", &table), &meta, &member("a.o/", b"code")].concat()
    }

    #[test]
    fn swaps_metadata_and_fixes_symbol_positions() {
        let (short, long) = (archive(b"old"), archive(b"much longer metadata"));
        assert_eq!(with_metadata_of(&long, &short).unwrap(), short);
        assert_eq!(with_metadata_of(&short, &long).unwrap(), long);
        assert!(with_metadata_of(b"!<arch>\n", &short).is_err());
    }
}
