//! Data-only compatibility decisions, shared by AHAP and the fleet wire.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Compatibility {
    SameMajor,
    Legacy,
    Unknown,
    UpdateRemote,
    UpdateLocal,
}

fn major(version: &str) -> Option<u32> {
    let (a, b) = version.split_once('.')?;
    fn number(part: &str) -> Option<u32> {
        (!part.is_empty()
            && (part.len() == 1 || !part.starts_with('0'))
            && part.bytes().all(|b| b.is_ascii_digit()))
        .then(|| part.parse().ok()).flatten()
    }
    number(b)?;
    number(a)
}

pub fn compare(local: &str, advertised: Option<&str>, legacy: &str) -> Compatibility {
    let (Some(local), Some(remote)) = (major(local), major(advertised.unwrap_or(legacy))) else {
        return Compatibility::Unknown;
    };
    match local.cmp(&remote) {
        std::cmp::Ordering::Greater => Compatibility::UpdateRemote,
        std::cmp::Ordering::Less => Compatibility::UpdateLocal,
        std::cmp::Ordering::Equal if advertised.is_none() => Compatibility::Legacy,
        std::cmp::Ordering::Equal => Compatibility::SameMajor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_major_mismatch_requires_an_update() {
        use Compatibility::*;
        for (offered, expected) in [
            (Some("1.0"), SameMajor),
            (Some("1.25"), SameMajor),
            (Some("1.00"), Unknown),
            (Some("1.0.0"), Unknown),
            (Some("+1.0"), Unknown),
            (Some("1"), Unknown),
            (Some(""), Unknown),
            (Some("2.0"), UpdateLocal),
            (Some("0.9"), UpdateRemote),
            (None, Legacy),
        ] {
            assert_eq!(compare("1.1", offered, "1.0"), expected);
        }
        assert_eq!(compare("2.0", None, "1.0"), UpdateRemote);
    }
}
