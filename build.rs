use chrono::Utc;
use std::process::Command;

#[path = "src/search/search_tokens/packed/ranks.rs"]
mod index;

// Store each ordinary key once, grouped by bucket, in rank order.
// A four-byte header contains its length (low byte) and rank (high 24 bits).
fn pack(name: &str, encoder: tiktoken_rs::CoreBPE, ranks: u32, special: Option<usize>) {
    assert!(ranks <= 1 << 24);
    let keys: Vec<_> = encoder
        ._decode_native_and_split((0..ranks).collect())
        .collect();
    assert_eq!(
        keys.len(),
        ranks as usize,
        "unexpected rank count for {name}"
    );
    let mut packed = vec![0xff; index::PAIRS * 4];
    let mut buckets = vec![Vec::new(); index::BUCKETS];
    for (rank, bytes) in keys.iter().enumerate() {
        if Some(rank) == special {
            assert_eq!(bytes, b"<|endoftext|>");
            continue;
        }
        assert!(!bytes.is_empty());
        if let Some(i) = index::ascii_pair(bytes) {
            packed[i * 4..][..4].copy_from_slice(&(rank as u32).to_le_bytes());
            continue;
        }
        let bucket = &mut buckets[index::bucket(bytes)];
        let len = u8::try_from(bytes.len()).expect("token length");
        bucket.extend_from_slice(&((rank as u32) << 8 | u32::from(len)).to_le_bytes());
        bucket.extend_from_slice(bytes);
    }
    let mut offset = packed.len() + (index::BUCKETS + 1) * 4;
    for bucket in &buckets {
        packed.extend_from_slice(&u32::try_from(offset).unwrap().to_le_bytes());
        offset += bucket.len();
    }
    packed.extend_from_slice(&u32::try_from(offset).unwrap().to_le_bytes());
    for bucket in buckets {
        packed.extend(bucket);
    }
    for (rank, bytes) in keys.iter().enumerate() {
        let expected = (Some(rank) != special).then_some(rank as u32);
        assert_eq!(index::lookup(&packed, bytes), expected);
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let path = out.join(name);
    if std::fs::read(&path).as_deref().ok() != Some(packed.as_slice()) {
        std::fs::write(path, packed).expect("write packed vocabulary");
    }
}

// Use the same Unicode properties as the tokenizer regexes. Alphabetic
// and numeric predicates from the standard library have different semantics.
fn write_piece_classes() {
    use regex_syntax::hir::{Class, HirKind};
    use std::collections::BTreeMap;

    // Store transitions, including gaps between adjacent ranges. Tabs are
    // whitespace without the special meaning of a literal space, CR or LF.
    let mut starts = BTreeMap::from([(0u32, b'!')]);
    for (property, byte) in [(r"\p{L}", b'a'), (r"\p{N}", b'0'), (r"\s", b'\t')] {
        let parsed = regex_syntax::parse(property).unwrap();
        let HirKind::Class(Class::Unicode(class)) = parsed.kind() else {
            panic!("expected a Unicode class for {property}");
        };
        for range in class.iter() {
            starts.insert(range.start() as u32, byte);
            starts.entry(range.end() as u32 + 1).or_insert(b'!');
        }
    }
    let transitions: Vec<_> = starts.into_iter().collect();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("piece_classes.rs"), format!("&{transitions:?}"))
        .expect("write Unicode token classes");
}

fn main() {
    write_piece_classes();
    // cl100k places all special tokens after the ordinary ranks.
    pack(
        "p50k.ranks",
        tiktoken_rs::p50k_base().unwrap(),
        50_281,
        Some(50_256),
    );
    pack(
        "cl100k.ranks",
        tiktoken_rs::cl100k_base().unwrap(),
        100_256,
        None,
    );
    // Get git hash
    let git_hash = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .map(|output| {
            if output.status.success() {
                String::from_utf8(output.stdout)
                    .unwrap_or_else(|_| "unknown".to_string())
                    .trim()
                    .to_string()
            } else {
                "unknown".to_string()
            }
        })
        .unwrap_or_else(|_| "unknown".to_string());

    // Get current UTC time
    let build_date = Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string();

    println!("cargo:rustc-env=GIT_HASH={git_hash}");
    println!("cargo:rustc-env=BUILD_DATE={build_date}");

    // In a linked checkout .git is a file. In the daemon package it
    // lives above this directory. Watching missing paths rebuilds both
    // binaries on every invocation, even when the revision is unchanged.
    println!("cargo:rerun-if-changed=build.rs");
    if let Ok(paths) = Command::new("git")
        .args([
            "rev-parse",
            "--git-path",
            "HEAD",
            "--git-path",
            "refs/heads",
        ])
        .output()
    {
        if paths.status.success() {
            for path in String::from_utf8_lossy(&paths.stdout).lines() {
                if std::path::Path::new(path).exists() {
                    println!("cargo:rerun-if-changed={path}");
                }
            }
        }
    }
}
