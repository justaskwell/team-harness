#![expect(
    clippy::manual_assert_eq,
    reason = "Keep keys and values out of assertion failures."
)]
use super::*;

fn sample() -> Entries {
    Entries::from([
        (
            "SERVICE_TOKEN".to_owned(),
            Entry {
                id: new_id().unwrap(),
                value: " 合成 空格=$x\n\"二\" ".into(),
            },
        ),
        (
            "EMPTY".to_owned(),
            Entry {
                id: new_id().unwrap(),
                value: String::new(),
            },
        ),
    ])
}

#[test]
fn empty_and_multiline_roundtrip_with_distinct_keys() {
    for entries in [Entries::new(), sample()] {
        let (snapshot, key) = seal("team", "5", &entries).unwrap();
        let (other, next) = seal("team", "5", &entries).unwrap();
        assert_ne!(snapshot, other);
        assert!(key != next);
        let restored = open("team", "5", &snapshot, &key).unwrap();
        assert_eq!(restored.len(), entries.len());
        for (name, entry) in &entries {
            assert!(restored[name].value == entry.value);
            assert_eq!(restored[name].id, entry.id);
        }
        assert!(open("other", "5", &snapshot, &key).is_err());
        assert!(open("team", "4", &snapshot, &key).is_err());
        assert!(open("team", "5", &snapshot, &next).is_err());
        let mut bytes = STANDARD.decode(&snapshot).unwrap();
        bytes[0] ^= 1;
        assert!(open("team", "5", &STANDARD.encode(&bytes), &key).is_err());
        for invalid in ["", "!", "QQ=="] {
            assert!(open("team", "5", invalid, &key).is_err());
            assert!(open("team", "5", &snapshot, invalid).is_err());
        }
    }
}

#[test]
fn key_envelope_protects_metadata_and_authenticates_kek() {
    let kek = STANDARD.encode([4; 32]);
    let key = STANDARD.encode([5; 32]);
    let envelope = wrap_key(&key, &kek, b"team a").unwrap();
    assert!(*unwrap_key(&envelope, &kek, b"team a").unwrap() == key);
    assert!(unwrap_key(&envelope, &kek, b"team b").is_err());
    assert!(unwrap_key(&envelope, &key, b"team a").is_err());
    assert!(unwrap_key("!", &kek, b"team a").is_err());
    assert!(wrap_key(&key, "!", b"team a").is_err());
}

#[test]
fn reject_duplicate_and_excess_entries_before_use() {
    let entries = sample();
    let pair = entries.first_key_value().unwrap();
    let mut bytes = serde_json::to_vec(&[pair, pair]).unwrap();
    let key = STANDARD.encode([1; 32]);
    let snapshot = encrypt(&key, &context("team", "5").unwrap(), &mut bytes).unwrap();
    assert!(open("team", "5", &snapshot, &key).is_err());
    let mut entries = entries;
    entries.get_mut("EMPTY").unwrap().id = entries["SERVICE_TOKEN"].id.clone();
    assert!(seal("team", "1", &entries).is_err());
    let large = (0..10)
        .map(|i| {
            (
                format!("VAR_{i}"),
                Entry {
                    id: i.to_string(),
                    value: "x".repeat(32 * 1024),
                },
            )
        })
        .collect();
    assert_eq!(seal("team", "1", &large).unwrap_err(), Error::TooLarge);
}

#[test]
fn reject_launch_controls_nul_and_unsupported_sizes() {
    for name in [
        "",
        "42",
        "A-B",
        "A=B",
        "é",
        "TH_EXEC",
        "PATH",
        "HOME",
        "BASH_ENV",
        "LC_ALL",
        "GIT_SSH_COMMAND",
        "DYLD_INSERT_LIBRARIES",
        "LD_PRELOAD",
        "NODE_OPTIONS",
    ] {
        assert!(!valid_name(name));
    }
    assert!(valid_name("_abc9"));
    assert!(valid_name("GITHUB_TOKEN"));
    assert!(valid_name("GIT_TOKEN"));
    assert!(valid_value(""));
    assert!(!valid_value("a\0b"));
    assert!(!valid_value(&"a".repeat(32 * 1024 + 1)));
}
