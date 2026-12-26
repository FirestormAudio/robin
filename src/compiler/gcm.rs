//! GCC's module files (`.gcm`): a 32-bit ELF file of its own kind, written by `gcc/cp/module.cc`.

use crate::{Error, Result};

const HEADER: usize = 52;
/// The size of an entry of the section table.
const SECTION: usize = 40;
/// Every section and the section table begin at a multiple of this.
const ALIGN: usize = 16;
// Where fields are, in the header.
const IDENT_VERSION: usize = 6;
const FILE_VERSION: usize = 20;
const HEADER_SIZE: usize = 40;
const SECTION_TABLE: usize = 32;
const SECTION_SIZE: usize = 46;
const SECTION_COUNT: usize = 48;
const STRING_TABLE_INDEX: usize = 50;
// Where fields are, in an entry of the section table.
const NAME: usize = 0;
const TYPE: usize = 4;
const OFFSET: usize = 16;
const SIZE: usize = 20;
const LINK: usize = 24;

const STRTAB: u32 = 3;
/// In a count of the header: the real one is in section 0.
const IN_SECTION_0: u16 = 0xffff;
const README: &[u8] = b".gnu.c++.README\0";

/// The module file with the section `.gnu.c++.README` one zero byte long, and the string table and the section table
/// moved up behind it. No section changes its number.
///
/// GCC writes the working folder and the time into that section, which is outside the checksum and which it never
/// reads. Without them the file is the same in every checkout. A file that is not laid out as GCC 16 writes it is an
/// error, so that none is stored damaged, or with a path in it.
pub fn without_readme(gcm: &[u8]) -> Result<Vec<u8>> {
    let header = part(gcm, 0, HEADER)?;
    if !header.starts_with(b"\x7fELF") {
        return Err(unknown("it is not an ELF file"));
    }
    if header[4] != 1 {
        return Err(unknown("it is not 32-bit"));
    }
    // GCC writes in the host's byte order.
    if header[5] != if cfg!(target_endian = "little") { 1 } else { 2 } {
        return Err(unknown("it is not in this machine's byte order"));
    }
    if usize::from(half(header, SECTION_SIZE)) != SECTION {
        return Err(unknown("its section headers have another size"));
    }
    // All else that GCC writes is the same in every file: both versions are 1, then the size of this header, and the
    // rest is zero. The checked bytes, and where the section table is and its counts, are taken as they are.
    let mut written = [0; HEADER];
    written[..IDENT_VERSION].copy_from_slice(&header[..IDENT_VERSION]);
    written[IDENT_VERSION] = 1;
    written[FILE_VERSION..FILE_VERSION + 4].copy_from_slice(&1u32.to_ne_bytes());
    written[SECTION_TABLE..SECTION_TABLE + 4].copy_from_slice(&header[SECTION_TABLE..SECTION_TABLE + 4]);
    written[HEADER_SIZE..HEADER_SIZE + 2].copy_from_slice(&(HEADER as u16).to_ne_bytes());
    written[SECTION_SIZE..].copy_from_slice(&header[SECTION_SIZE..]);
    if header != written {
        return Err(unknown("its header is not the one GCC writes"));
    }

    let table_at = word(header, SECTION_TABLE) as usize;
    let mut count = usize::from(half(header, SECTION_COUNT));
    let mut names = usize::from(half(header, STRING_TABLE_INDEX));
    // A file with very many sections.
    if half(header, SECTION_COUNT) == IN_SECTION_0 || half(header, STRING_TABLE_INDEX) == IN_SECTION_0 {
        let first = part(gcm, table_at, SECTION)?;
        if half(header, SECTION_COUNT) == IN_SECTION_0 {
            count = word(first, SIZE) as usize;
        }
        if half(header, STRING_TABLE_INDEX) == IN_SECTION_0 {
            names = word(first, LINK) as usize;
        }
    }
    // A length that does not fit in memory is past the end too.
    let table = part(gcm, table_at, count.saturating_mul(SECTION))?;
    // GCC pads the table, and nothing follows.
    if gcm.len() != (table_at + table.len()).next_multiple_of(ALIGN) {
        return Err(unknown("the section table is not at the end of the file"));
    }
    let contents = |section: &[u8]| part(gcm, word(section, OFFSET) as usize, word(section, SIZE) as usize);

    let Some(string_table) = table.chunks_exact(SECTION).nth(names).filter(|section| word(section, TYPE) == STRTAB)
    else {
        return Err(unknown("it has no string table"));
    };
    let strings = contents(string_table)?;

    // Section 0 is the empty one, which may hold the counts.
    let mut readme = None;
    for (index, section) in table.chunks_exact(SECTION).enumerate().skip(1) {
        let Some(name) = strings.get(word(section, NAME) as usize..) else {
            return Err(unknown("a section's name is not in the string table"));
        };
        if name.starts_with(README) && readme.replace((index, section)).is_some() {
            return Err(unknown("it has two README sections"));
        }
    }
    let Some((readme, readme_section)) = readme else {
        return Err(unknown("it has no README section"));
    };
    let start = word(readme_section, OFFSET) as usize;
    let end = start + contents(readme_section)?.len();
    if start < HEADER {
        return Err(unknown("the README section is inside the header"));
    }
    if !start.is_multiple_of(ALIGN) {
        return Err(unknown("the README section is not aligned"));
    }

    // Only what is moved may follow the README: the rest is cut off behind it.
    for (index, section) in table.chunks_exact(SECTION).enumerate().skip(1) {
        let (at, length) = (word(section, OFFSET) as usize, contents(section)?.len());
        if length > 0 && at < HEADER {
            return Err(unknown("a section is inside the header"));
        }
        if index != readme && index != names && at + length > start {
            return Err(unknown("a section comes after the README"));
        }
    }
    // Each follows at the next multiple, so that no bytes which no section describes are cut off. All three ends are
    // inside the file, so rounding them up cannot overflow.
    let strings_at = word(string_table, OFFSET) as usize;
    if strings_at != end.next_multiple_of(ALIGN) || table_at != (strings_at + strings.len()).next_multiple_of(ALIGN) {
        return Err(unknown("the string table and section table do not come directly after the README"));
    }

    let align = |file: &mut Vec<u8>| file.resize(file.len().next_multiple_of(ALIGN), 0);
    let mut emptied = gcm[..start].to_vec();
    emptied.push(0);
    align(&mut emptied);
    let new_strings_at = emptied.len();
    emptied.extend_from_slice(strings);
    align(&mut emptied);
    let new_table_at = emptied.len();
    emptied.extend_from_slice(table);
    align(&mut emptied);
    set(&mut emptied, SECTION_TABLE, new_table_at)?;
    set(&mut emptied, new_table_at + readme * SECTION + SIZE, 1)?;
    set(&mut emptied, new_table_at + names * SECTION + OFFSET, new_strings_at)?;
    Ok(emptied)
}

fn unknown(why: &str) -> Error {
    Error(format!("Robin does not know the module format of this GCC: {why}"))
}

/// The `length` bytes at `at`, which have to be in the file.
fn part(gcm: &[u8], at: usize, length: usize) -> Result<&[u8]> {
    let found = at.checked_add(length).and_then(|end| gcm.get(at..end));
    found.ok_or_else(|| unknown("it names bytes past its end"))
}

fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes([bytes[at], bytes[at + 1]])
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn set(bytes: &mut [u8], at: usize, value: usize) -> Result<()> {
    let value = u32::try_from(value).map_err(|_| unknown("it is too large"))?;
    bytes[at..at + 4].copy_from_slice(&value.to_ne_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGBITS: u32 = 1;
    const STRTAB: u32 = 3;
    const README: &str = ".gnu.c++.README";

    fn set(file: &mut [u8], at: usize, value: u32) {
        file[at..at + 4].copy_from_slice(&value.to_ne_bytes());
    }

    fn set_half(file: &mut [u8], at: usize, value: u16) {
        file[at..at + 2].copy_from_slice(&value.to_ne_bytes());
    }

    fn get(file: &[u8], at: usize) -> u32 {
        u32::from_ne_bytes(file[at..at + 4].try_into().unwrap())
    }

    /// Where the field `field` of section `section` is.
    fn field(file: &[u8], section: usize, field: usize) -> usize {
        get(file, 32) as usize + 40 * section + field
    }

    const NAME: usize = 0;
    const TYPE: usize = 4;
    const OFFSET: usize = 16;
    const SIZE: usize = 20;
    const LINK: usize = 24;

    /// A module file as GCC lays it out: the header, the sections, the string table and the section table, each at a
    /// multiple of 16 bytes. Section 0 is empty and the string table is the last one.
    fn module_file(sections: &[(&str, &[u8])]) -> Vec<u8> {
        let align = |file: &mut Vec<u8>| file.resize(file.len().next_multiple_of(16), 0);
        let mut file = vec![0; 52];
        align(&mut file);
        let mut strings = vec![0];
        let mut table = vec![[0u32; 10]];
        for (name, contents) in sections {
            table.push([strings.len() as u32, PROGBITS, 0, 0, file.len() as u32, contents.len() as u32, 0, 0, 0, 0]);
            strings.extend(name.bytes().chain([0]));
            file.extend_from_slice(contents);
            align(&mut file);
        }
        let name = strings.len() as u32;
        strings.extend(b".strtab\0");
        table.push([name, STRTAB, 0, 0, file.len() as u32, strings.len() as u32, 0, 0, 0, 0]);
        file.extend(strings);
        align(&mut file);
        let at = file.len() as u32;
        file.extend(table.iter().flatten().flat_map(|word| word.to_ne_bytes()));
        align(&mut file);
        file[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', 1, if cfg!(target_endian = "little") { 1 } else { 2 }, 1]);
        set(&mut file, 20, 1);
        set(&mut file, 32, at);
        set_half(&mut file, 40, 52);
        set_half(&mut file, 46, 40);
        set_half(&mut file, 48, table.len() as u16);
        set_half(&mut file, 50, table.len() as u16 - 1);
        file
    }

    /// Sections 1 (`.cfg`), 2 (the README) and 3 (the string table).
    fn valid(readme: &[u8]) -> Vec<u8> {
        module_file(&[(".gnu.c++.cfg", b"config"), (README, readme)])
    }

    /// The same file, with both counts in section 0, as GCC writes a file with very many sections.
    fn escaped(mut file: Vec<u8>) -> Vec<u8> {
        for (header, kept) in [(48, SIZE), (50, LINK)] {
            let count = u16::from_ne_bytes([file[header], file[header + 1]]);
            let at = field(&file, 0, kept);
            set(&mut file, at, count.into());
            set_half(&mut file, header, 0xffff);
        }
        file
    }

    fn long_readme() -> Vec<u8> {
        b"cwd: /home/somebody/checkout\0".repeat(9)
    }

    #[track_caller]
    fn refused(file: &[u8], why: &str) {
        let error = without_readme(file).expect_err(why).0;
        assert!(error.starts_with("Robin does not know the module format of this GCC"), "{error}");
        assert!(error.contains(why), "{error}");
    }

    /// `valid` with one word changed.
    fn with(section: usize, at: usize, value: u32) -> Vec<u8> {
        let mut file = valid(&long_readme());
        let at = field(&file, section, at);
        set(&mut file, at, value);
        file
    }

    #[test]
    fn empties_the_readme_and_moves_the_rest_up() {
        let emptied = without_readme(&valid(&long_readme())).unwrap();
        assert_eq!(emptied, valid(b"\0"));
        assert_eq!(without_readme(&emptied).unwrap(), emptied);
    }

    #[test]
    fn writes_padding_as_zeros() {
        // With five entries, the section table is padded too.
        fn file(readme: &[u8]) -> Vec<u8> {
            module_file(&[(".gnu.c++.cfg", b"config"), (".gnu.c++.pnd", b"more"), (README, readme)])
        }
        let mut padded = file(&long_readme());
        let end = |section| {
            (get(&padded, field(&padded, section, OFFSET)) + get(&padded, field(&padded, section, SIZE))) as usize
        };
        let paddings = [
            end(3)..get(&padded, field(&padded, 4, OFFSET)) as usize,
            end(4)..get(&padded, 32) as usize,
            field(&padded, 5, 0)..padded.len(),
        ];
        for padding in paddings {
            assert!(!padding.is_empty());
            padded[padding].fill(0xaa);
        }
        assert_eq!(without_readme(&padded).unwrap(), file(b"\0"));
    }

    #[test]
    fn reads_the_counts_from_section_0() {
        let emptied = without_readme(&escaped(valid(&long_readme()))).unwrap();
        assert_eq!(emptied, escaped(valid(b"\0")));
    }

    #[test]
    fn refuses_another_header() {
        for (at, byte, why) in [(1, b'F', "ELF"), (4, 2, "32-bit"), (5, 3, "byte order"), (46, 41, "section headers")] {
            let mut file = valid(&long_readme());
            file[at] = byte;
            refused(&file, why);
        }
        let mut file = valid(&long_readme());
        file[5] ^= 3;
        refused(&file, "byte order");
    }

    #[test]
    fn refuses_a_header_with_another_constant() {
        // Each field that GCC leaves zero, and each that it sets to a fixed value.
        for at in [6, 7, 8, 9, 15, 16, 18, 20, 24, 28, 36, 40, 42, 44] {
            let mut file = valid(&long_readme());
            file[at] ^= 2;
            refused(&file, "header");
        }
    }

    #[test]
    fn refuses_what_is_not_inside_the_file() {
        let mut file = valid(&long_readme());
        set(&mut file, 32, u32::MAX);
        refused(&file, "past its end");
        let mut file = valid(&long_readme());
        set_half(&mut file, 48, 0xfffe);
        refused(&file, "past its end");
        let mut file = escaped(valid(&long_readme()));
        let at = field(&file, 0, SIZE);
        set(&mut file, at, u32::MAX);
        refused(&file, "past its end");
        let mut file = valid(&long_readme());
        set_half(&mut file, 50, 4);
        refused(&file, "no string table");
        let mut file = escaped(valid(&long_readme()));
        let at = field(&file, 0, LINK);
        set(&mut file, at, u32::MAX);
        refused(&file, "no string table");
        refused(&with(3, TYPE, PROGBITS), "no string table");
        refused(&with(3, SIZE, u32::MAX), "past its end");
        refused(&with(2, OFFSET, u32::MAX), "past its end");
        refused(&with(2, SIZE, u32::MAX), "past its end");
        refused(&with(1, NAME, u32::MAX), "name");
    }

    #[test]
    fn refuses_no_readme_or_two() {
        refused(&module_file(&[(".gnu.c++.cfg", b"config")]), "no README");
        refused(&module_file(&[(".gnu.c++.README2", b"text")]), "no README");
        refused(&module_file(&[(README, b"one"), (README, b"two")]), "two README");
    }

    #[test]
    fn refuses_another_order() {
        refused(&module_file(&[(README, b"text"), (".gnu.c++.cfg", b"config")]), "after the README");
        // A section that ends inside the README, and one that begins after it.
        refused(&with(1, SIZE, 17), "after the README");
        let strings_at = get(&valid(&long_readme()), field(&valid(&long_readme()), 3, OFFSET));
        refused(&with(1, OFFSET, strings_at), "after the README");
        refused(&with(2, OFFSET, 0), "header");
        // The string table before the README: here its copy in the first section.
        let strings: &[u8] = b"\0.gnu.c++.cfg\0.gnu.c++.README\0.strtab\0";
        let mut file = module_file(&[(".gnu.c++.cfg", strings), (README, &long_readme())]);
        let copy = get(&file, field(&file, 1, OFFSET));
        let at = field(&file, 3, OFFSET);
        set(&mut file, at, copy);
        refused(&file, "do not come directly after");
        // A string table that runs into the section table.
        refused(&with(3, SIZE, 64), "do not come directly after");
        // Bytes that no section describes, between the README and the string table, and between that and the section
        // table.
        let file = valid(&long_readme());
        for (at, strings_move) in [(get(&file, field(&file, 3, OFFSET)), 4096), (get(&file, 32), 0)] {
            let mut wider = file.clone();
            let strings_at = field(&wider, 3, OFFSET);
            set(&mut wider, strings_at, get(&file, strings_at) + strings_move);
            set(&mut wider, 32, get(&file, 32) + 4096);
            wider.splice(at as usize..at as usize, [0xab; 4096]);
            refused(&wider, "do not come directly after");
        }
        // A README that does not begin at a multiple of 16, and a section that begins in the header.
        let readme_at = get(&file, field(&file, 2, OFFSET));
        refused(&with(2, OFFSET, readme_at + 1), "aligned");
        refused(&with(1, OFFSET, 36), "header");
        let mut file = valid(&long_readme());
        file.extend([0; 16]);
        refused(&file, "end of the file");
    }

    #[test]
    fn refuses_a_file_cut_short() {
        for file in [valid(&long_readme()), escaped(valid(&long_readme()))] {
            for length in 0..file.len() {
                refused(&file[..length], "");
            }
        }
    }

    #[test]
    fn never_panics_on_a_damaged_file() {
        for file in [valid(&long_readme()), escaped(valid(&long_readme()))] {
            for at in 0..file.len() {
                for byte in [0, 1, 0x7f, 0xff] {
                    let mut damaged = file.clone();
                    damaged[at] = byte;
                    if let Ok(emptied) = without_readme(&damaged) {
                        assert_eq!(without_readme(&emptied).unwrap(), emptied, "byte {at} as {byte}");
                    }
                }
            }
        }
    }

    /// With the real g++: what two folders make becomes the same, and GCC reads it as before.
    #[cfg(target_os = "linux")]
    #[test]
    fn module_files_of_two_folders_become_the_same() {
        use std::fs;
        use std::path::Path;
        use std::process::Command;

        let major = Command::new("g++")
            .arg("-dumpversion")
            .output()
            .ok()
            .and_then(|found| String::from_utf8(found.stdout).ok()?.trim().split('.').next()?.parse::<u32>().ok());
        if major.is_none_or(|major| major < 16) {
            eprintln!("skipped: this test does nothing without a g++ of version 16 or newer");
            return;
        }
        // The paths in the map are relative: a BMI holds those of its imports.
        fn compile(folder: &Path, source: &str) {
            let done = Command::new("g++")
                .args(["-std=c++23", "-fmodules", "-x", "c++", "-c", source])
                .current_dir(folder)
                .env("CXX_MODULE_MAPPER", "map")
                .output()
                .unwrap();
            assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        }
        let temp = tempfile::tempdir().unwrap();
        let folders = [temp.path().join("a"), temp.path().join("a-much-longer-name")];
        for folder in &folders {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join("map"), "low low.gcm\nmid mid.gcm\n").unwrap();
            let low = "module;\n#include <vector>\nexport module low;\n\
                       export inline int low() { return std::vector<int>{1, 2}.size(); }\n";
            fs::write(folder.join("low.cppm"), low).unwrap();
            let mid = "export module mid;\nimport low;\nexport inline int mid() { return low() + 1; }\n";
            fs::write(folder.join("mid.cppm"), mid).unwrap();
            fs::write(folder.join("main.cpp"), "import mid;\nint main() { return mid() - 3; }\n").unwrap();
            compile(folder, "low.cppm");
            compile(folder, "mid.cppm");
        }

        compile(&folders[0], "main.cpp");
        let object = fs::read(folders[0].join("main.o")).unwrap();
        fs::remove_file(folders[0].join("main.o")).unwrap();
        for name in ["low.gcm", "mid.gcm"] {
            let [first, second] = folders.each_ref().map(|folder| fs::read(folder.join(name)).unwrap());
            assert_ne!(first, second, "{name} holds nothing of its folder");
            let [first, second] = [first, second].map(|file| without_readme(&file).unwrap());
            assert!(first == second, "{name} still differs between the folders");
            fs::write(folders[0].join(name), first).unwrap();
        }
        compile(&folders[0], "main.cpp");
        assert!(fs::read(folders[0].join("main.o")).unwrap() == object, "main.o differs");
    }
}
