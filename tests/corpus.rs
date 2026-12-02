use minip_backend::{
    adapter::{Core, Listeners, render, select},
    profile::{decode_base64, parse},
    routing::{PROXY, Policy},
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Record {
    status: serde_json::Value,
    encoding: String,
    body: String,
}

#[test]
fn parses_each_successful_response_offline() {
    let mut bodies = 0;
    let mut accepted = 0;
    let mut rejected = 0;
    let mut total = 0;
    let mut reasons = std::collections::BTreeMap::new();
    for line in include_str!("../test_subs.txt").lines() {
        let Record {
            status,
            encoding,
            body,
        } = serde_json::from_str(line).expect("valid fixture record");
        if !matches!(status.as_u64(), Some(200..=299)) {
            continue;
        }
        let bytes = match encoding.as_str() {
            "utf-8" => body.into_bytes(),
            "base64" => decode_base64(&body).expect("valid fixture encoding"),
            _ => panic!("unsupported fixture encoding"),
        };
        let report = parse(&bytes);
        bodies += 1;
        accepted += report.profiles.len();
        rejected += report.rejected.len();
        total += report.profiles.len() + report.rejected.len();
        assert!(report.recognized);
        assert!(!report.profiles.is_empty());
        for entry in report.rejected {
            *reasons.entry(entry.reason).or_insert(0) += 1;
        }
        for profile in report.profiles {
            let choice = select(&profile, Core::SingBox).expect("select a capable adapter");
            assert!(
                render(
                    &profile,
                    choice.core,
                    &Policy::parse(PROXY).unwrap(),
                    Listeners {
                        traffic: 1080,
                        gateway: 1081
                    }
                )
                .is_ok()
            );
        }
    }
    assert_eq!(bodies, 7);
    assert!(accepted > 1500);
    assert_eq!(accepted + rejected, total);
    eprintln!("offline corpus: {accepted} accepted, {rejected} rejected ({reasons:?})");
}

#[test]
fn independently_preserves_valid_neighbors() {
    let report = parse(b"socks5://alice:secret@localhost:1080#first\nvless://invalid@localhost:443\nsocks5://bob:other@localhost:1081#last");
    assert_eq!(report.profiles.len(), 2);
    assert_eq!(report.rejected[0].entry, 2);
    let rendered = render(
        &report.profiles[1],
        Core::SingBox,
        &Policy::parse(PROXY).unwrap(),
        Listeners {
            traffic: 1080,
            gateway: 1082,
        },
    )
    .unwrap();
    assert_eq!(rendered["outbounds"][0]["password"], "other");
}
