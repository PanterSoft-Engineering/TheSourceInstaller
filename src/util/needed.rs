//! The shared libraries a program names in its link entries: `DT_NEEDED` in ELF
//! files, `LC_LOAD_DYLIB` in Mach-O files.

/// Empty for anything that is neither, or is cut off.
pub fn needed_libraries(data: &[u8]) -> Vec<String> {
    if data.starts_with(b"\x7fELF") {
        return elf(data).unwrap_or_default();
    }
    if data.starts_with(b"\xca\xfe\xba\xbe") {
        // A universal binary holds one Mach-O file per architecture. Java classes
        // have the same first bytes; what they "contain" is not Mach-O.
        return (0..number(data, 4, 4, false).unwrap_or(0).min(16) as usize)
            .filter_map(|i| number(data, 8 + i * 20 + 8, 4, false))
            .filter_map(|offset| macho(data.get(offset as usize..)?))
            .flatten()
            .collect();
    }
    macho(data).unwrap_or_default()
}

fn number(data: &[u8], at: usize, len: usize, little: bool) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(len)?)?;
    let add = |n: u64, b: &u8| n << 8 | u64::from(*b);
    Some(if little {
        bytes.iter().rev().fold(0, add)
    } else {
        bytes.iter().fold(0, add)
    })
}

fn text(data: &[u8], at: usize) -> Option<String> {
    let rest = data.get(at..)?;
    let end = rest.iter().position(|b| *b == 0)?;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

fn elf(data: &[u8]) -> Option<Vec<String>> {
    let wide = *data.get(4)? == 2;
    let little = *data.get(5)? == 1;
    let word = if wide { 8 } else { 4 };
    let num = |at: usize, len| number(data, at, len, little).map(|n| n as usize);
    let (table, entry_size, entries) = if wide {
        (num(32, 8)?, num(54, 2)?, num(56, 2)?)
    } else {
        (num(28, 4)?, num(42, 2)?, num(44, 2)?)
    };
    // (type, file offset, address, size) of every segment.
    let segments: Vec<[usize; 4]> = (0..entries)
        .map(|i| {
            let at = table.checked_add(i * entry_size)?;
            Some(if wide {
                [
                    num(at, 4)?,
                    num(at + 8, 8)?,
                    num(at + 16, 8)?,
                    num(at + 32, 8)?,
                ]
            } else {
                [
                    num(at, 4)?,
                    num(at + 4, 4)?,
                    num(at + 8, 4)?,
                    num(at + 16, 4)?,
                ]
            })
        })
        .collect::<Option<_>>()?;
    let Some([_, dynamic, _, size]) = segments.iter().find(|s| s[0] == 2) else {
        return Some(Vec::new()); // statically linked
    };
    let (mut names, mut strings) = (Vec::new(), None);
    for i in 0..size / (2 * word) {
        let at = dynamic.checked_add(i * 2 * word)?;
        match (num(at, word)?, num(at + word, word)?) {
            (0, _) => break,
            (1, name) => names.push(name),
            (5, address) => strings = Some(address),
            _ => {}
        }
    }
    let address = strings?;
    let [_, offset, start, _] = segments
        .iter()
        .find(|s| s[0] == 1 && address >= s[2] && address - s[2] < s[3])?;
    let table = offset.checked_add(address - start)?;
    names
        .iter()
        .map(|n| text(data, table.checked_add(*n)?))
        .collect()
}

fn macho(data: &[u8]) -> Option<Vec<String>> {
    let mut at = match data.get(..4)? {
        b"\xcf\xfa\xed\xfe" => 32,
        b"\xce\xfa\xed\xfe" => 28,
        _ => return None,
    };
    let num = |at: usize| number(data, at, 4, true).map(|n| n as usize);
    let mut names = Vec::new();
    for _ in 0..num(16)? {
        let (command, size) = (num(at)?, num(at + 4)?);
        // LC_LOAD_DYLIB and its lazy, weak, re-export and upward variants
        if matches!(
            command,
            0xc | 0x20 | 0x8000_0018 | 0x8000_001f | 0x8000_0023
        ) {
            names.push(text(data, at.checked_add(num(at + 8)?)?)?);
        }
        at = at.checked_add(size.max(8))?;
    }
    Some(names)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal 64-bit ELF file that needs `names`.
    pub(crate) fn elf_needing(names: &[&str]) -> Vec<u8> {
        let (mut strings, mut dynamic) = (vec![0u8], Vec::new());
        for name in names {
            dynamic.extend([1, strings.len() as u64]);
            strings.extend(name.as_bytes());
            strings.push(0);
        }
        let headers = 64 + 2 * 56;
        let table = headers + (dynamic.len() + 4) * 8;
        let base = 0x40_0000;
        dynamic.extend([5, (base + table) as u64, 0, 0]);
        let mut out = b"\x7fELF\x02\x01\x01".to_vec();
        out.resize(64, 0);
        out[32..40].copy_from_slice(&64u64.to_le_bytes());
        out[54..56].copy_from_slice(&56u16.to_le_bytes());
        out[56..58].copy_from_slice(&2u16.to_le_bytes());
        for (kind, offset, size) in [
            (1u64, 0, table + strings.len()),
            (2, headers, dynamic.len() * 8),
        ] {
            for n in [
                kind,
                offset as u64,
                (base + offset) as u64,
                0,
                size as u64,
                0,
                0,
            ] {
                out.extend(n.to_le_bytes());
            }
        }
        out.extend(dynamic.iter().flat_map(|n| n.to_le_bytes()));
        out.extend(strings);
        out
    }

    #[test]
    fn elf_link_entries_are_read() {
        let file = elf_needing(&["libz.so.1", "libc.so.6"]);
        assert_eq!(needed_libraries(&file), ["libz.so.1", "libc.so.6"]);
        for cut in 0..file.len() {
            needed_libraries(&file[..cut]); // must not panic
        }
    }

    #[test]
    fn this_test_program_needs_the_system_library() {
        let data = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let system = if cfg!(target_os = "macos") {
            "/usr/lib/libSystem.B.dylib"
        } else if cfg!(target_env = "gnu") && cfg!(target_os = "linux") {
            "libc.so.6"
        } else {
            return;
        };
        let names = needed_libraries(&data);
        assert!(names.iter().any(|n| n == system), "{names:?}");
    }

    #[test]
    fn other_files_need_nothing() {
        for data in [
            &b""[..],
            b"#!/bin/sh\n",
            b"\xca\xfe\xba\xbe\0\0\0\x34\0\x10",
        ] {
            assert!(needed_libraries(data).is_empty());
        }
    }
}
