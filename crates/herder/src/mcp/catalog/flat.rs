use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flat {
    pub name: &'static str,
    pub tool: &'static str,
    pub action: Option<&'static str>,
    pub description: &'static str,
    pub read_only: bool,
}

const EMPTY_FLAT: Flat = Flat { name: "", tool: "", action: None, description: "", read_only: false };

/// Joins the discovery table halves at compile time; the result is the same slice of rows.
pub(super) const fn concat_flat<const N: usize>(parts: &[&[Flat]]) -> [Flat; N] {
    let mut out = [EMPTY_FLAT; N];
    let mut at = 0;
    let mut part = 0;
    while part < parts.len() {
        let rows = parts[part];
        let mut row = 0;
        while row < rows.len() {
            out[at] = rows[row];
            at += 1;
            row += 1;
        }
        part += 1;
    }
    assert!(at == N);
    out
}

/// What `tools/list` shows.
pub const ADVERTISED: &[Flat] = &concat_flat::<{ FLAT_ROWS_A.len() + FLAT_ROWS_B.len() }>(&[FLAT_ROWS_A, FLAT_ROWS_B]);

/// Everything that answers by name: the advertised tools, herder's own calls and retired tools.
pub const FLAT: &[Flat] =
    &concat_flat::<{ ADVERTISED.len() + FLAT_ROWS_INTERNAL.len() + FLAT_ROWS_RETIRED.len() }>(&[
        ADVERTISED,
        FLAT_ROWS_INTERNAL,
        FLAT_ROWS_RETIRED,
    ]);

pub const TOOL_NAMES: [&str; ADVERTISED.len()] = {
    let mut names = [""; ADVERTISED.len()];
    let mut at = 0;
    while at < names.len() {
        names[at] = ADVERTISED[at].name;
        at += 1;
    }
    names
};
