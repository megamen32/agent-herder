//! Pure: whether the watched files changed. The effects only stat the files; no content is read
//! unless a stamp moved.

/// What a stat tells about a file: a change of any field counts as a change of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub mtime_ns: i128,
    pub size: u64,
    pub ino: u64,
}

/// Pure: `mtime_sec`/`mtime_nsec` as the OS reports them.
pub fn stamp(mtime_sec: i64, mtime_nsec: i64, size: u64, ino: u64) -> Stamp {
    Stamp {
        mtime_ns: i128::from(mtime_sec) * 1_000_000_000 + i128::from(mtime_nsec),
        size,
        ino,
    }
}

/// Pure: the watched set moved, including a file that appeared or vanished.
pub fn changed(before: &[Option<Stamp>], now: &[Option<Stamp>]) -> bool {
    before != now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table() {
        let a = Some(stamp(10, 5, 100, 7));
        let cases: Vec<(&str, Vec<Option<Stamp>>, Vec<Option<Stamp>>, bool)> = vec![
            ("nothing moved", vec![a], vec![a], false),
            ("mtime moved", vec![a], vec![Some(stamp(10, 6, 100, 7))], true),
            ("size moved", vec![a], vec![Some(stamp(10, 5, 101, 7))], true),
            ("inode moved", vec![a], vec![Some(stamp(10, 5, 100, 8))], true),
            ("file vanished", vec![a], vec![None], true),
            ("file appeared", vec![None], vec![a], true),
            ("one more profile in the set", vec![a], vec![a, a], true),
            ("empty and empty", vec![], vec![], false),
        ];
        for (name, before, now, want) in cases {
            assert_eq!(changed(&before, &now), want, "{name}");
        }
    }

    #[test]
    fn stamp_combines_seconds_and_nanoseconds() {
        assert_eq!(stamp(1, 2, 0, 0).mtime_ns, 1_000_000_002);
        assert_eq!(stamp(-1, 0, 0, 0).mtime_ns, -1_000_000_000);
    }
}
