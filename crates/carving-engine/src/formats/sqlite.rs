use super::Found;
use crate::Kind;
use crate::reader::Reader;
use rescue_core::Confidence;

pub(super) fn parse(r: &mut Reader, start: u64) -> Option<Found> {
    let h = r.array::<108>(start)?;
    let be32 = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
    let page = match u16::from_be_bytes([h[16], h[17]]) {
        1 => 65536u64,
        n if n >= 512 && n.is_power_of_two() => u64::from(n),
        _ => return None,
    };
    let pages = u64::from(be32(28));
    let cells = u64::from(u16::from_be_bytes([h[103], h[104]]));
    if !matches!(h[18], 1 | 2)
        || !matches!(h[19], 1 | 2)
        || h[21..24] != [64, 32, 32]
        || pages == 0
        // The page count is only trustworthy when this matches.
        || be32(24) != be32(92)
        || u64::from(be32(32)) > pages
        || be32(44) > 4
        || be32(56) > 3
        || !matches!(h[100], 0x05 | 0x0d)
        || 108 + 2 * cells > page
    {
        return None;
    }
    let size = page * pages;
    if size > r.len - start {
        let len = r.len - start;
        return (len >= page).then(|| Found::cut(Kind::Sqlite, len, page));
    }
    Some(
        Found::whole(Kind::Sqlite, size, Confidence::Medium)
            .note("The header was checked and the length taken from its page count; other pages were not examined."),
    )
}
