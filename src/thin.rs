//! Thin archives, which name their objects rather than hold them.
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Whether the archives that Robin links are such. Apple's linker cannot read them, and on Windows nobody has tried.
pub const USED: bool = cfg!(target_os = "linux");

const MAGIC: &[u8; 8] = b"!<thin>\n";
/// How long what comes before each part is.
const HEADER: usize = 60;

/// The paths of the objects of the archive at `path`, relative to its folder. No paths if it is not thin, and None if it
/// cannot be read.
pub fn members(path: &Path) -> Option<Vec<String>> {
    let mut file = BufReader::new(File::open(path).ok()?);
    let mut magic = Vec::new();
    file.by_ref().take(MAGIC.len() as u64).read_to_end(&mut magic).ok()?;
    if magic != MAGIC {
        return Some(vec![]);
    }
    // The symbols come first, if there are any, and then all the paths.
    loop {
        let mut header = [0; HEADER];
        file.read_exact(&mut header).ok()?;
        let name = std::str::from_utf8(&header[..16]).ok()?.trim_end();
        let size: u64 = std::str::from_utf8(&header[48..58]).ok()?.trim_end().parse().ok()?;
        match name {
            "/" | "/SYM64/" => file.seek(SeekFrom::Current(i64::try_from(size.next_multiple_of(2)).ok()?)).ok()?,
            "//" => {
                let mut paths = Vec::new();
                file.take(size).read_to_end(&mut paths).ok()?;
                let is_whole = paths.len() as u64 == size;
                let paths = String::from_utf8(paths).ok().filter(|_| is_whole)?;
                // Each ends so. An empty line may fill up the rest.
                let paths = paths.split("/\n").filter(|path| !path.trim().is_empty());
                return Some(paths.map(String::from).collect());
            }
            _ => return None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8]) -> Option<Vec<String>> {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), bytes).unwrap();
        members(file.path())
    }

    fn part(name: &str, contents: &str) -> String {
        format!("{name:<16}{:<32}{:<10}`\n{contents}", "0", contents.len())
    }

    #[test]
    fn finds_the_paths() {
        let paths = part("//", "../aa/x.o/\n../bb/a b.o/\n\n");
        let wanted = Some(vec!["../aa/x.o".to_string(), "../bb/a b.o".into()]);
        for symbols in ["".into(), part("/", "abcd"), part("/", "abc") + "\n", part("/SYM64/", "abcd")] {
            assert_eq!(read(format!("!<thin>\n{symbols}{paths}{}", part("/0", "")).as_bytes()), wanted);
        }
        assert_eq!(read(b"!<arch>\n"), Some(vec![]));
        assert_eq!(read(b""), Some(vec![]));
    }

    #[test]
    fn a_damaged_one_is_not_read() {
        let good = format!("!<thin>\n{}{}", part("/", "abcd"), part("//", "../aa/x.o/\n../b/y.o/\n"));
        for length in 8..good.len() {
            assert_eq!(read(&good.as_bytes()[..length]), None, "{length}");
        }
        assert_eq!(read(format!("!<thin>\n{}", part("x.o", "")).as_bytes()), None);
    }
}
