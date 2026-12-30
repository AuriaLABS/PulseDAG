use std::collections::BTreeMap;

use super::*;

fn output(n: u64, amount: u64) -> Utxo {
    let txid = hex::encode(Sha256::digest(n.to_le_bytes()));
    Utxo {
        outpoint: OutPoint {
            txid,
            index: (n % 3) as u32,
        },
        address: format!("pulseq{:058}", n % 97),
        amount,
        coinbase: n.is_multiple_of(2),
        height: n,
    }
}

fn tree<'u>(outputs: impl IntoIterator<Item = &'u Utxo>) -> StateTreeV3 {
    let mut tree = StateTreeV3::default();
    for output in outputs {
        tree.insert(output);
    }
    tree
}

/// The definition, written without the incremental code: split a set by its first
/// differing bit.
fn defined(outputs: &[&Utxo]) -> Digest32 {
    fn node(mut leaves: Vec<(Digest32, Digest32)>) -> Digest32 {
        leaves.sort();
        if leaves.len() == 1 {
            return leaves[0].1;
        }
        let bit = split(&leaves[0].0, &leaves[leaves.len() - 1].0).unwrap();
        let (ones, zeros) = leaves
            .into_iter()
            .partition(|leaf| bit_of(&leaf.0, bit) == 1);
        let mut hash = tagged(NODE_DOMAIN);
        hash.update(bit.to_le_bytes());
        hash.update(node(zeros));
        hash.update(node(ones));
        hash.finalize().into()
    }
    let leaves = outputs.iter().map(|output| {
        let key = key_of(&output.outpoint);
        (key, leaf_of(&key, output))
    });
    let mut hash = tagged(ROOT_DOMAIN);
    hash.update((outputs.len() as u64).to_le_bytes());
    if !outputs.is_empty() {
        hash.update(node(leaves.collect()));
    }
    hash.finalize().into()
}

#[test]
fn the_root_only_depends_on_the_set_of_outputs() {
    let mut random = 11_u64;
    let mut next = |below: u64| {
        random = random
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (random >> 33) % below
    };
    let (mut tree_now, mut set) = (StateTreeV3::default(), BTreeMap::new());
    for step in 0..3_000 {
        let n = next(120);
        if next(2) == 0 {
            let output = output(n, step);
            tree_now.insert(&output);
            set.insert(n, output);
        } else {
            let known = set.remove(&n).is_some();
            assert_eq!(tree_now.remove(&output(n, 0).outpoint), known);
        }
        assert_eq!(tree_now.len(), set.len() as u64);
        if step % 7 == 0 {
            let outputs: Vec<_> = set.values().collect();
            let root = tree_now.root();
            assert_eq!(root, defined(&outputs));
            assert_eq!(root, tree(outputs.into_iter().rev()).root());
        }
    }
    // Back to nothing.
    for output in set.values() {
        assert!(tree_now.remove(&output.outpoint));
    }
    assert!(tree_now.is_empty());
    assert_eq!(tree_now.root(), StateTreeV3::default().root());
}

#[test]
fn every_field_changes_the_root() {
    let base: Vec<_> = (0..9).map(|n| output(n, 5)).collect();
    let root = tree(&base).root();
    let changes: [fn(&mut Utxo); 6] = [
        |output| output.outpoint.txid.replace_range(..1, "g"),
        |output| output.outpoint.index += 1,
        |output| output.address.push('x'),
        |output| output.amount += 1,
        |output| output.coinbase = !output.coinbase,
        |output| output.height += 1,
    ];
    for change in changes {
        let mut other = base.clone();
        change(&mut other[4]);
        assert_ne!(tree(&other).root(), root);
    }
    assert_ne!(tree(&base[1..]).root(), root);
}

/// Pins the format. The proposal gives the same values from independent Python code.
#[test]
fn fixed_values() {
    let roots = [0, 1, 2, 100].map(|count| {
        let outputs: Vec<_> = (0..count).map(|n| output(n, n + 1)).collect();
        hex::encode(tree(&outputs).root())
    });
    let expected = [
        "7122cde8d9c7f4290044f32fa2246037d840d279ec1939425d8455dd45c39761",
        "25b18e940d2d114b1cf4ff21b3e84eb0c2a1426824fbbe80bf2d8d66fc657edd",
        "af1440fc3b5175b7518551d2b60098c0569bda59868b0d954a5fa5313329f05f",
        "84b2fb8ffa5c76c33e853d88397636442326073485b7f99fd7da3ea769a7a50b",
    ];
    assert_eq!(roots, expected);
}

#[test]
#[ignore = "measures; run explicitly in a release build"]
fn measure() {
    use std::time::Instant;
    for size in [20_000_u64, 100_000, 1_000_000] {
        let mut outputs = BTreeMap::new();
        let mut tree = StateTreeV3::default();
        let start = Instant::now();
        for n in 0..size {
            let output = output(n, n);
            tree.insert(&output);
            outputs.insert(output.outpoint.clone(), output);
        }
        tree.root();
        let build = start.elapsed();
        let start = Instant::now();
        crate::state::state_root_of(outputs.len(), outputs.iter());
        let flat = start.elapsed();
        let (mut small, mut full) = (Vec::new(), Vec::new());
        for round in 0..200 {
            // One claim, as in a block without spends.
            let start = Instant::now();
            tree.insert(&output(size + round, 1));
            tree.root();
            small.push(start.elapsed());
            // 128 spends with one input and two outputs each.
            let gone: Vec<_> = (0..128).map(|n| output(round * 128 + n, 0)).collect();
            let new: Vec<_> = (0..256)
                .map(|n| output(2 * size + round * 256 + n, 0))
                .collect();
            let start = Instant::now();
            for output in &gone {
                tree.remove(&output.outpoint);
            }
            for output in &new {
                tree.insert(output);
            }
            tree.root();
            full.push(start.elapsed());
        }
        small.sort();
        full.sort();
        println!(
            "{size} outputs: flat {flat:?}, tree: empty block {:?}, full block {:?}, build {build:?}",
            small[100], full[100]
        );
    }
}
