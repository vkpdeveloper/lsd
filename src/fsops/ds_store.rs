//! Finder's Put Back records, read from the `.DS_Store` file in the Trash.
//! lsd only reads these files, never writes them.
//!
//! A `.DS_Store` is a buddy allocator holding a B-tree of records, each a
//! file name, a four-letter code and a typed value. Put Back uses `ptbL`, the
//! folder an item came from, relative to the top of its disk, and `ptbN`, its
//! name there. The format is described at
//! <https://metacpan.org/dist/Mac-Finder-DSStore/view/DSStoreFormat.pod>.

use std::collections::HashSet;

/// Where Finder would put the item called `name` back: the folder it came
/// from, relative to the top of the disk, and its name there if Finder kept
/// one. None when Finder has no record of it, or the file can't be read.
pub fn put_back(store: &[u8], name: &str) -> Option<(String, Option<String>)> {
    let records = records(store)?;
    let text = |code: &[u8; 4]| {
        records
            .iter()
            .find(|r| r.name == name && &r.code == code)
            .and_then(|r| r.text.clone())
    };
    Some((text(b"ptbL")?, text(b"ptbN")))
}

struct Record {
    name: String,
    code: [u8; 4],
    /// The value when it is text.
    text: Option<String>,
}

/// Every record in the store, or None when it isn't one or is garbled.
fn records(bytes: &[u8]) -> Option<Vec<Record>> {
    let mut head = Reader::new(bytes);
    if head.u32()? != 1 || head.take(4)? != b"Bud1" {
        return None;
    }
    let (offset, size) = (head.u32()?, head.u32()?);
    let mut root = Reader::new(block_at(bytes, offset, size)?);
    let count = root.u32()? as usize;
    root.u32()?;
    let addresses = (0..count)
        .map(|_| root.u32())
        .collect::<Option<Vec<u32>>>()?;
    // The list has room for a multiple of 256 addresses.
    root.take((count.next_multiple_of(256) - count) * 4)?;
    let mut dsdb = None;
    for _ in 0..root.u32()? {
        let len = root.u8()?;
        let name = root.take(len.into())?;
        let block = root.u32()?;
        if name == b"DSDB" {
            dsdb = Some(block);
        }
    }
    // An address keeps the block's offset in its high bits and the log2
    // of its size in the low five.
    let block = |id: u32| {
        let address = *addresses.get(id as usize)?;
        let size = 1u32.checked_shl(address & 0x1f)?;
        block_at(bytes, address & !0x1f, size).map(Reader::new)
    };
    let top = block(dsdb?)?.u32()?;
    let mut out = Vec::new();
    node(&block, top, &mut HashSet::new(), &mut out)?;
    Some(out)
}

/// A block's bytes. Offsets count from the fifth byte of the file.
fn block_at(bytes: &[u8], offset: u32, size: u32) -> Option<&[u8]> {
    let start = (offset as usize).checked_add(4)?;
    let end = start.checked_add(size as usize)?.min(bytes.len());
    bytes.get(start..end)
}

/// Adds the records of B-tree node `id`, and of the nodes under it, to
/// `out`. A node seen before means a garbled file, not a loop to follow.
fn node<'a>(
    block: &impl Fn(u32) -> Option<Reader<'a>>,
    id: u32,
    seen: &mut HashSet<u32>,
    out: &mut Vec<Record>,
) -> Option<()> {
    if !seen.insert(id) || seen.len() > 64 * 1024 {
        return None;
    }
    let mut r = block(id)?;
    // The child after the last record, or 0 in a leaf, where records
    // have no children before them either.
    let last = r.u32()?;
    for _ in 0..r.u32()? {
        if last != 0 {
            node(block, r.u32()?, seen, out)?;
        }
        out.push(record(&mut r)?);
    }
    if last != 0 {
        node(block, last, seen, out)?;
    }
    Some(())
}

fn record(r: &mut Reader) -> Option<Record> {
    let len = r.u32()? as usize;
    let name = String::from_utf16_lossy(&r.utf16(len)?);
    let code = r.take(4)?.try_into().ok()?;
    let mut text = None;
    let skip = match r.take(4)? {
        b"bool" => 1,
        b"long" | b"shor" | b"type" => 4,
        b"comp" | b"dutc" => 8,
        b"blob" => r.u32()? as usize,
        b"ustr" => {
            let len = r.u32()? as usize;
            text = String::from_utf16(&r.utf16(len)?).ok();
            0
        }
        // The size of a value of another type is unknown, so nothing
        // after it can be read.
        _ => return None,
    };
    r.take(skip)?;
    Some(Record { name, code, text })
}

/// Big-endian numbers and UTF-16 text, in order.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes, at: 0 }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let out = self.bytes.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(out)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn utf16(&mut self, units: usize) -> Option<Vec<u16>> {
        let bytes = self.take(units.checked_mul(2)?)?;
        let (pairs, _) = bytes.as_chunks::<2>();
        Some(pairs.iter().map(|&pair| u16::from_be_bytes(pair)).collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn utf16(s: &str) -> Vec<u8> {
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut out = (units.len() as u32).to_be_bytes().to_vec();
        out.extend(units.iter().flat_map(|u| u.to_be_bytes()));
        out
    }

    /// A record for the item called `name`.
    pub fn record(name: &str, code: &[u8; 4], kind: &[u8; 4], value: &[u8]) -> Vec<u8> {
        [&utf16(name), code.as_slice(), kind, value].concat()
    }

    /// A text record, as Put Back's are.
    pub fn text(name: &str, code: &[u8; 4], value: &str) -> Vec<u8> {
        record(name, code, b"ustr", &utf16(value))
    }

    pub fn leaf(records: &[Vec<u8>]) -> Vec<u8> {
        let mut out = [0u32, records.len() as u32].map(u32::to_be_bytes).concat();
        out.extend(records.concat());
        out
    }

    /// A node over child nodes: each record has the one before it, and
    /// `last` comes after them all. Nodes are numbered from 2, as `store`
    /// places them.
    pub fn internal(last: u32, records: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut out = [last, records.len() as u32].map(u32::to_be_bytes).concat();
        for (child, record) in records {
            out.extend(child.to_be_bytes());
            out.extend(record);
        }
        out
    }

    /// A `.DS_Store` as Finder lays one out: the allocator's header and its
    /// own block (block 0) with the address of every block and the
    /// directory naming the B-tree's block (1), then the B-tree's nodes, the
    /// first of them the top one.
    pub fn store(nodes: &[Vec<u8>]) -> Vec<u8> {
        const SIZE: usize = 0x1000;
        let count = nodes.len() + 2;
        let offset = |id: usize| ((id + 1) * SIZE) as u32;
        let be = |ns: &[u32]| ns.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>();

        let mut own = be(&[count as u32, 0]);
        own.extend(be(&(0..count)
            .map(|id| offset(id) | 12)
            .collect::<Vec<_>>()));
        own.resize(8 + 256 * 4, 0);
        own.extend(be(&[1]));
        own.push(4);
        own.extend(b"DSDB");
        own.extend(be(&[1]));
        // 32 empty lists of free blocks.
        own.extend(be(&[0; 32]));
        let tree = be(&[2, 0, 0, nodes.len() as u32, SIZE as u32]);

        let mut file = vec![0; 4 + offset(count) as usize];
        file[..20].copy_from_slice(
            &[
                be(&[1]),
                b"Bud1".to_vec(),
                be(&[offset(0), SIZE as u32, offset(0)]),
            ]
            .concat(),
        );
        let blocks = [own, tree].into_iter().chain(nodes.iter().cloned());
        for (id, block) in blocks.enumerate() {
            assert!(block.len() <= SIZE);
            let at = 4 + offset(id) as usize;
            file[at..at + block.len()].copy_from_slice(&block);
        }
        file
    }

    #[test]
    fn finds_put_back_records_anywhere_in_the_tree() {
        // Other records around them, of every type, are stepped over.
        let others = |name: &str| {
            vec![
                record(
                    name,
                    b"Iloc",
                    b"blob",
                    &[[0, 0, 0, 8].as_slice(), &[1; 8]].concat(),
                ),
                record(name, b"ICVO", b"bool", &[1]),
                record(name, b"lg1S", b"long", &7u32.to_be_bytes()),
                record(name, b"modD", b"dutc", &[2; 8]),
                record(name, b"vSrn", b"shor", &1u32.to_be_bytes()),
                record(name, b"vstl", b"type", b"icnv"),
            ]
        };
        let first = [
            others("a.txt"),
            vec![
                text("a.txt", b"ptbL", "Users/me/Desktop/"),
                text("a.txt", b"ptbN", "a.txt"),
            ],
        ]
        .concat();
        let second = [
            vec![text("old 10.32.07.txt", b"ptbL", "Users/me/Documents/")],
            vec![text("old 10.32.07.txt", b"ptbN", "old.txt")],
            others("z"),
        ]
        .concat();
        let store = store(&[
            internal(4, &[(3, text("café", b"ptbL", "Users/me/Music/"))]),
            leaf(&first),
            leaf(&second),
        ]);

        assert_eq!(
            put_back(&store, "a.txt"),
            Some(("Users/me/Desktop/".into(), Some("a.txt".into())))
        );
        assert_eq!(
            put_back(&store, "old 10.32.07.txt"),
            Some(("Users/me/Documents/".into(), Some("old.txt".into())))
        );
        assert_eq!(
            put_back(&store, "café"),
            Some(("Users/me/Music/".into(), None))
        );
        // Records, but none for Put Back.
        assert_eq!(put_back(&store, "z"), None);
        assert_eq!(put_back(&store, "missing"), None);
    }

    #[test]
    fn garbled_files_give_nothing() {
        let good = store(&[leaf(&[text("a", b"ptbL", "Users/me/")])]);
        assert!(put_back(&good, "a").is_some());
        assert_eq!(put_back(b"", "a"), None);
        assert_eq!(put_back(&good[..good.len() / 2], "a"), None);
        // A value of a type it doesn't know.
        let odd = store(&[leaf(&[record("a", b"ptbL", b"what", b"????")])]);
        assert_eq!(put_back(&odd, "a"), None);
        // A node that leads back to itself.
        let looped = store(&[internal(2, &[])]);
        assert_eq!(put_back(&looped, "a"), None);
    }
}
