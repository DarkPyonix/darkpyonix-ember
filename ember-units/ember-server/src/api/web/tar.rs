//! A ustar archive written in memory, for the offline-page snapshot of a web screen (`FR-S20`
//! (4)). Only what a snapshot needs: folders and regular files, mode 0755 and 0644, no owner and
//! no time. A path longer than the 100-byte name field gets a pax `path` record first (POSIX.1-2001),
//! which every current tar reader understands.

const BLOCK: usize = 512;

/// The archive being written.
#[derive(Default)]
pub struct Tar {
    data: Vec<u8>,
}

impl Tar {
    /// A folder entry; `path` is relative and has no trailing `/`.
    pub fn dir(&mut self, path: &str) {
        self.entry(&format!("{path}/"), b'5', 0o755, &[]);
    }

    /// A regular file at the relative `path`.
    pub fn file(&mut self, path: &str, content: &[u8]) {
        self.entry(path, b'0', 0o644, content);
    }

    /// The bytes written so far, the entries' contents included.
    pub fn size(&self) -> usize {
        self.data.len()
    }

    /// The finished archive: the entries and two zero blocks.
    pub fn finish(mut self) -> Vec<u8> {
        self.data.extend_from_slice(&[0; 2 * BLOCK]);
        self.data
    }

    fn entry(&mut self, path: &str, kind: u8, mode: u32, content: &[u8]) {
        if path.len() > 100 {
            let record = pax_record("path", path);
            self.header("PaxHeader", b'x', 0o644, record.len() as u64);
            self.body(record.as_bytes());
        }
        let name = truncate(path, 100);
        self.header(name, kind, mode, content.len() as u64);
        self.body(content);
    }

    fn header(&mut self, name: &str, kind: u8, mode: u32, size: u64) {
        let mut h = [0u8; BLOCK];
        h[..name.len()].copy_from_slice(name.as_bytes());
        put_octal(&mut h[100..108], mode as u64);
        put_octal(&mut h[108..116], 0);
        put_octal(&mut h[116..124], 0);
        put_octal(&mut h[124..136], size);
        put_octal(&mut h[136..148], 0);
        h[148..156].copy_from_slice(b"        ");
        h[156] = kind;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        let checksum = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(checksum.as_bytes());
        self.data.extend_from_slice(&h);
    }

    fn body(&mut self, content: &[u8]) {
        self.data.extend_from_slice(content);
        let pad = (BLOCK - content.len() % BLOCK) % BLOCK;
        self.data.extend(std::iter::repeat_n(0u8, pad));
    }
}

/// `value` as zero-padded octal filling `field` but its last byte, which stays NUL.
fn put_octal(field: &mut [u8], value: u64) {
    let digits = field.len() - 1;
    let text = format!("{value:0digits$o}");
    field[..digits].copy_from_slice(&text.as_bytes()[text.len() - digits..]);
    field[digits] = 0;
}

/// The longest prefix of `s` of at most `max` bytes that ends on a character boundary.
fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// One pax record, `"<length> <key>=<value>\n"`, where the length counts the whole record.
fn pax_record(key: &str, value: &str) -> String {
    let rest = format!(" {key}={value}\n");
    let mut length = rest.len() + 1;
    while length.to_string().len() + rest.len() != length {
        length = length.to_string().len() + rest.len();
    }
    format!("{length}{rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_s20_tar_headers_have_a_valid_checksum_and_padded_bodies() {
        let mut tar = Tar::default();
        tar.dir("assets");
        tar.file("assets/app.js", b"x");
        let data = tar.finish();
        assert_eq!(data.len(), 512 + 512 + 512 + 1024);
        for header in [&data[..512], &data[512..1024]] {
            let stored = u32::from_str_radix(std::str::from_utf8(&header[148..154]).unwrap(), 8).unwrap();
            let mut copy = header.to_vec();
            copy[148..156].copy_from_slice(b"        ");
            assert_eq!(stored, copy.iter().map(|b| *b as u32).sum::<u32>());
            assert_eq!(&header[257..263], b"ustar\0");
        }
        assert_eq!(&data[..7], b"assets/");
        assert_eq!(data[156], b'5');
        assert_eq!(&data[512 + 124..512 + 136], b"00000000001\0");
    }

    #[test]
    fn fr_s20_tar_a_long_path_gets_a_pax_record() {
        let long = format!("{}/index.html", "d".repeat(120));
        let mut tar = Tar::default();
        tar.file(&long, b"<p>");
        let data = tar.finish();
        assert_eq!(data[156], b'x');
        let record = pax_record("path", &long);
        assert_eq!(&data[512..512 + record.len()], record.as_bytes());
        let (length, _) = record.split_once(' ').unwrap();
        assert_eq!(length.parse::<usize>().unwrap(), record.len());
    }
}
