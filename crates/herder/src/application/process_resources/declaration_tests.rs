use super::declarations::*;
use super::*;

#[test]
fn declaration_decision_table() {
    let record = |reference: &str, principal: &str, purpose: &str| AdvisoryDeclaration {
        declaration_ref: reference.into(),
        resource_ref: ResourceRef("fixture-resource".into()),
        principal_ref: principal.into(),
        worktree: "/fixture/worktree".into(),
        scope: "src".into(),
        purpose: purpose.into(),
        expires_at: "2099-01-01T00:00:00Z".into(),
    };
    let alice = record("declaration-alice", "alice", "review");
    let bob = record("declaration-bob", "bob", "build");
    let after = record("declaration-after", "carol", "docs");
    let updated = record("declaration-alice", "alice", "updated purpose");
    let another = record("declaration-new", "alice", "another scope");
    let mut expired = alice.clone();
    expired.expires_at = "2000-01-01T00:00:00Z".into();
    let remove = |reference: &str| PreparedDeclaration::Remove {
        declaration_ref: reference.into(),
    };
    let cases = [
        (
            "new alice set",
            "alice",
            PreparedDeclaration::Set(alice.clone()),
            vec![],
            DeclarationDecision::Insert(alice.clone()),
        ),
        (
            "same set still replaces and persists",
            "alice",
            PreparedDeclaration::Set(alice.clone()),
            vec![bob.clone(), alice.clone(), after.clone()],
            DeclarationDecision::Replace {
                index: 1,
                record: alice.clone(),
            },
        ),
        (
            "changed purpose replaces exact declaration",
            "alice",
            PreparedDeclaration::Set(updated.clone()),
            vec![bob.clone(), alice.clone(), after.clone()],
            DeclarationDecision::Replace {
                index: 1,
                record: updated,
            },
        ),
        (
            "new reference does not replace caller's other declaration",
            "alice",
            PreparedDeclaration::Set(another.clone()),
            vec![alice.clone(), bob.clone()],
            DeclarationDecision::Insert(another),
        ),
        (
            "another authorized principal may declare",
            "bob",
            PreparedDeclaration::Set(bob.clone()),
            vec![alice.clone()],
            DeclarationDecision::Insert(bob.clone()),
        ),
        (
            "owner removes middle item",
            "alice",
            remove("declaration-alice"),
            vec![bob.clone(), alice.clone(), after.clone()],
            DeclarationDecision::Remove {
                index: 1,
                declaration_ref: "declaration-alice".into(),
            },
        ),
        (
            "owner removes first item",
            "bob",
            remove("declaration-bob"),
            vec![bob.clone(), alice.clone()],
            DeclarationDecision::Remove {
                index: 0,
                declaration_ref: "declaration-bob".into(),
            },
        ),
        (
            "foreign principal cannot remove",
            "bob",
            remove("declaration-alice"),
            vec![bob.clone(), alice.clone(), after],
            DeclarationDecision::RejectOtherPrincipal,
        ),
        (
            "principal prefix is not an owner",
            "alice-extra",
            remove("declaration-alice"),
            vec![alice.clone()],
            DeclarationDecision::RejectOtherPrincipal,
        ),
        (
            "principal is case sensitive",
            "Alice",
            remove("declaration-alice"),
            vec![alice.clone()],
            DeclarationDecision::RejectOtherPrincipal,
        ),
        (
            "missing remove from empty store",
            "alice",
            remove("missing"),
            vec![],
            DeclarationDecision::NotFound,
        ),
        (
            "missing remove from nonempty store",
            "alice",
            remove("missing"),
            vec![alice, bob],
            DeclarationDecision::NotFound,
        ),
        (
            "owner may remove expired advisory metadata",
            "alice",
            remove("declaration-alice"),
            vec![expired],
            DeclarationDecision::Remove {
                index: 0,
                declaration_ref: "declaration-alice".into(),
            },
        ),
    ];
    for (name, principal, operation, existing, expected) in cases {
        assert_eq!(
            decide_declaration(&PrincipalId(principal.into()), operation, &existing),
            expected,
            "{name}",
        );
    }
}

#[test]
fn declaration_expiry_preserves_second_precision_and_timestamp_validation() {
    let cases = [
        (
            "before deadline",
            "unix-seconds:2",
            1_999,
            Ok(ExpiryDecision::Current),
        ),
        (
            "at deadline",
            "unix-seconds:2",
            2_000,
            Ok(ExpiryDecision::Expired),
        ),
        (
            "after deadline",
            "unix-seconds:2",
            2_001,
            Ok(ExpiryDecision::Expired),
        ),
        (
            "fractional deadline rounds down",
            "1970-01-01T00:00:02.999Z",
            2_000,
            Ok(ExpiryDecision::Expired),
        ),
        (
            "leap day",
            "2024-02-29T00:00:00Z",
            1_709_164_799_999,
            Ok(ExpiryDecision::Current),
        ),
        (
            "leap day boundary",
            "2024-02-29T00:00:00Z",
            1_709_164_800_000,
            Ok(ExpiryDecision::Expired),
        ),
        (
            "utc offset",
            "1970-01-01T01:00:02+01:00",
            2_000,
            Ok(ExpiryDecision::Expired),
        ),
        (
            "largest unix timestamp",
            "unix-seconds:18446744073709551615",
            u128::from(u64::MAX) * 1_000 - 1,
            Ok(ExpiryDecision::Current),
        ),
        ("empty", "", 0, Err(io::ErrorKind::InvalidInput)),
        (
            "invalid timestamp",
            "not-a-time",
            0,
            Err(io::ErrorKind::InvalidInput),
        ),
        (
            "invalid leap day",
            "2023-02-29T00:00:00Z",
            0,
            Err(io::ErrorKind::InvalidInput),
        ),
    ];
    for (case, expires_at, now_ms, expected) in cases {
        assert_eq!(
            declaration_expiry(expires_at, now_ms).map_err(|error| error.kind()),
            expected,
            "{case}"
        );
    }
}
