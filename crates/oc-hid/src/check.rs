//! Minimal HID report-descriptor analyser: validates item structure, balanced
//! collections and computes the bit length of every report. Used by tests to
//! prove that the descriptor and the byte packing in `report.rs` agree.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckError {
    Truncated { at: usize },
    LongItemUnsupported { at: usize },
    UnbalancedCollection { at: usize },
    UnclosedCollection,
    TooManyReportIds,
    ReportNotByteAligned { id: u8 },
    MainItemOutsideCollection { at: usize },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReportBits {
    pub id: u8,
    pub input: u32,
    pub output: u32,
    pub feature: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub reports: [ReportBits; 8],
    pub count: usize,
    pub top_level_collections: u32,
}

impl Summary {
    pub fn get(&self, id: u8) -> Option<ReportBits> {
        self.reports[..self.count].iter().copied().find(|r| r.id == id)
    }
}

pub fn analyze(desc: &[u8]) -> Result<Summary, CheckError> {
    let mut s = Summary::default();
    let mut i = 0;
    let mut depth: u32 = 0;
    let mut report_size: u32 = 0;
    let mut report_count: u32 = 0;
    let mut report_id: u8 = 0;

    while i < desc.len() {
        let prefix = desc[i];
        if prefix == 0xFE {
            return Err(CheckError::LongItemUnsupported { at: i });
        }
        let size = match prefix & 0x03 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if i + 1 + size > desc.len() {
            return Err(CheckError::Truncated { at: i });
        }
        let mut data: u32 = 0;
        for k in 0..size {
            data |= (desc[i + 1 + k] as u32) << (8 * k);
        }
        let kind = (prefix >> 2) & 0x03; // 0 main, 1 global, 2 local
        let tag = prefix >> 4;

        match (kind, tag) {
            // Main items
            (0, 0x8) | (0, 0x9) | (0, 0xB) => {
                if depth == 0 {
                    return Err(CheckError::MainItemOutsideCollection { at: i });
                }
                let bits = report_size * report_count;
                let slot = slot_for(&mut s, report_id)?;
                match tag {
                    0x8 => slot.input += bits,
                    0x9 => slot.output += bits,
                    _ => slot.feature += bits,
                }
            }
            (0, 0xA) => {
                if depth == 0 {
                    s.top_level_collections += 1;
                }
                depth += 1;
            }
            (0, 0xC) => {
                if depth == 0 {
                    return Err(CheckError::UnbalancedCollection { at: i });
                }
                depth -= 1;
            }
            // Global items
            (1, 0x7) => report_size = data,
            (1, 0x9) => report_count = data,
            (1, 0x8) => report_id = data as u8,
            _ => {}
        }
        i += 1 + size;
    }

    if depth != 0 {
        return Err(CheckError::UnclosedCollection);
    }
    for r in &s.reports[..s.count] {
        if r.input % 8 != 0 || r.output % 8 != 0 || r.feature % 8 != 0 {
            return Err(CheckError::ReportNotByteAligned { id: r.id });
        }
    }
    Ok(s)
}

fn slot_for(s: &mut Summary, id: u8) -> Result<&mut ReportBits, CheckError> {
    if let Some(pos) = s.reports[..s.count].iter().position(|r| r.id == id) {
        return Ok(&mut s.reports[pos]);
    }
    if s.count == s.reports.len() {
        return Err(CheckError::TooManyReportIds);
    }
    s.reports[s.count] = ReportBits { id, ..Default::default() };
    s.count += 1;
    Ok(&mut s.reports[s.count - 1])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::{Topology, MAX_REPORT_MAP};
    use crate::report::{CONSUMER_LEN, KEYBOARD_LEN, MOUSE_LEN};

    fn map(t: Topology) -> ([u8; MAX_REPORT_MAP], usize) {
        let mut buf = [0u8; MAX_REPORT_MAP];
        let n = t.write_report_map(&mut buf);
        (buf, n)
    }

    #[test]
    fn composite_report_sizes_match_packing() {
        let (buf, n) = map(Topology::Composite);
        let s = analyze(&buf[..n]).expect("valid descriptor");
        assert_eq!(s.top_level_collections, 3);
        let kb = s.get(1).unwrap();
        assert_eq!(kb.input, KEYBOARD_LEN as u32 * 8);
        assert_eq!(kb.output, 8);
        assert_eq!(s.get(2).unwrap().input, MOUSE_LEN as u32 * 8);
        assert_eq!(s.get(3).unwrap().input, CONSUMER_LEN as u32 * 8);
        assert!(s.get(0).is_none(), "every item must carry a report id");
    }

    #[test]
    fn composite_absolute_report_sizes_match_packing() {
        let (buf, n) = map(Topology::CompositeAbsolute);
        let s = analyze(&buf[..n]).expect("valid descriptor");
        assert_eq!(s.top_level_collections, 4);
        assert_eq!(s.get(4).unwrap().input, crate::report::ABSOLUTE_LEN as u32 * 8);
        assert_eq!(s.get(2).unwrap().input, crate::report::MOUSE_COMPACT_LEN as u32 * 8);
        // iOS parses collections in order: the absolute pointer must precede the relative mouse.
        let blocks = Topology::CompositeAbsolute.blocks();
        let abs = blocks.iter().position(|b| b[7] == 0x04).unwrap();
        let rel = blocks.iter().position(|b| b[7] == 0x02).unwrap();
        assert!(abs < rel);
        assert!(n <= MAX_REPORT_MAP);
    }

    #[test]
    fn keyboard_only_has_no_mouse() {
        let (buf, n) = map(Topology::KeyboardOnly);
        let s = analyze(&buf[..n]).unwrap();
        assert_eq!(s.top_level_collections, 2);
        assert!(s.get(2).is_none());
    }

    #[test]
    fn rejects_unbalanced() {
        assert_eq!(analyze(&[0xC0]), Err(CheckError::UnbalancedCollection { at: 0 }));
        assert_eq!(analyze(&[0xA1, 0x01]), Err(CheckError::UnclosedCollection));
        assert_eq!(analyze(&[0x26, 0xFF]), Err(CheckError::Truncated { at: 0 }));
    }
}
