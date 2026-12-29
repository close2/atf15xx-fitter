//! Bit-parallel 40-line Universal Interconnect Matrix (UIM) bipartite router
//! with Hall-violator witness extraction.

use std::collections::{BTreeMap, BTreeSet};

use crate::chipdb::{BlockInfo, SignalSource};

/// Route a block's required `SignalSource` fan-in through its 40 sparse UIM multiplexers.
///
/// Returns:
/// - `Ok(slot_to_source)` mapping used local UIM slot `0..40` -> `SignalSource`
/// - `Err(hall_witness)` listing the minimal subset of conflicting signals that cannot
///   simultaneously route into `block` (Hall's Marriage Theorem witness).
pub fn route_block_uim(
    block: &BlockInfo,
    required: &[SignalSource],
) -> Result<BTreeMap<usize, SignalSource>, Vec<SignalSource>> {
    if required.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut dedup: BTreeSet<&SignalSource> = BTreeSet::new();
    let unique: Vec<&SignalSource> = required.iter().filter(|s| dedup.insert(*s)).collect();
    if unique.len() > 40 {
        return Err(unique.into_iter().cloned().collect());
    }

    // Pair each source with its 40-bit UIM connectivity mask, sorting most-constrained first
    let mut items: Vec<(SignalSource, u64)> = Vec::with_capacity(unique.len());
    for src in unique {
        let mask = block.source_uim_mask.get(src).copied().unwrap_or(0);
        if mask == 0 {
            return Err(vec![src.clone()]);
        }
        items.push((src.clone(), mask));
    }
    items.sort_by_key(|(_, m)| m.count_ones());

    let masks: Vec<u64> = items.iter().map(|(_, m)| *m).collect();
    let mut slot_owner: [Option<usize>; 40] = [None; 40];

    for src_idx in 0..items.len() {
        let mut visited: u64 = 0;
        if !try_augment(src_idx, &masks, &mut slot_owner, &mut visited) {
            let mut witness = Vec::with_capacity(visited.count_ones() as usize + 1);
            witness.push(items[src_idx].0.clone());
            let mut vm = visited;
            while vm != 0 {
                let s = vm.trailing_zeros() as usize;
                vm &= vm - 1;
                if let Some(owner) = slot_owner[s] {
                    witness.push(items[owner].0.clone());
                }
            }
            return Err(witness);
        }
    }

    let mut result = BTreeMap::new();
    for (slot, owner_opt) in slot_owner.iter().enumerate() {
        if let Some(owner) = owner_opt {
            result.insert(slot, items[*owner].0.clone());
        }
    }
    Ok(result)
}

#[inline]
fn try_augment(
    src_idx: usize,
    masks: &[u64],
    slot_owner: &mut [Option<usize>; 40],
    visited: &mut u64,
) -> bool {
    let avail = masks[src_idx] & !*visited;

    // Fast path: claim an unoccupied UIM switch directly
    let mut free_scan = avail;
    while free_scan != 0 {
        let slot = free_scan.trailing_zeros() as usize;
        free_scan &= free_scan - 1;
        if slot_owner[slot].is_none() {
            slot_owner[slot] = Some(src_idx);
            return true;
        }
    }

    // Augmenting path search through occupied UIM switches
    let mut aug_scan = avail;
    while aug_scan != 0 {
        let slot = aug_scan.trailing_zeros() as usize;
        aug_scan &= aug_scan - 1;
        if (*visited & (1u64 << slot)) != 0 {
            continue;
        }
        *visited |= 1u64 << slot;
        if let Some(prev_owner) = slot_owner[slot] {
            if try_augment(prev_owner, masks, slot_owner, visited) {
                slot_owner[slot] = Some(src_idx);
                return true;
            }
        }
    }

    false
}
