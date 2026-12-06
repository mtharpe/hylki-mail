use super::{apply_row_edits, reverse_splices, row_edits, RowEdit, Slot};
use adw::prelude::*;
use relm4::gtk::{gio, glib};
use std::cell::RefCell;
use std::rc::Rc;

fn slot(i: usize) -> Slot {
    // The same message number in different accounts and folders.
    ((i % 3) as u32, ((i / 3) % 4) as u32, (i / 12) as u32)
}

fn keys(model: &gio::ListStore, from: u32, count: u32) -> Vec<Slot> {
    (from..from + count)
        .map(|i| {
            let item = model
                .item(i)
                .unwrap()
                .downcast::<glib::BoxedAnyObject>()
                .unwrap();
            let slot = *item.borrow::<Slot>();
            slot
        })
        .collect()
}

/// Exercise the same splice emitter as MessageModel on a headless GListModel.
/// A signal subscriber reads only the published added range to update its shadow.
fn replay(old: &[Slot], new: &[Slot], narrowing: bool) -> Vec<(u32, u32, u32)> {
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let original: Vec<_> = old.iter().copied().map(glib::BoxedAnyObject::new).collect();
    store.splice(0, 0, &original);
    let observations = Rc::new(RefCell::new(Vec::new()));
    let observed = observations.clone();
    store.connect_items_changed(move |store, pos, removed, added| {
        observed.borrow_mut().push((
            (pos, removed, added),
            keys(store, pos, added),
            keys(store, 0, store.n_items()),
        ));
    });

    let (edits, _) = row_edits(old, new);
    let reversed = narrowing && reverse_splices(old, new, &edits).is_some();
    let mut kept = Vec::new();
    let (mut oi, mut ni) = (0, 0);
    for e in &edits {
        match e {
            RowEdit::Keep => {
                kept.push((ni, original[oi].clone()));
                oi += 1;
                ni += 1;
            }
            RowEdit::Insert(_) => ni += 1,
            RowEdit::Remove => oi += 1,
        }
    }
    let mut updated = Vec::new();
    apply_row_edits(
        old,
        new,
        &edits,
        narrowing,
        |pos, remove, insert| {
            let items: Vec<_> = new[insert]
                .iter()
                .copied()
                .map(glib::BoxedAnyObject::new)
                .collect();
            store.splice(pos as u32, remove as u32, &items);
        },
        |pos| {
            let item = store
                .item(pos as u32)
                .unwrap()
                .downcast::<glib::BoxedAnyObject>()
                .unwrap();
            updated.push((pos, item));
        },
    );

    let mut shadow = old.to_vec();
    let mut signals = Vec::new();
    for ((pos, removed, added), inserted, actual) in observations.take() {
        shadow.splice(pos as usize..(pos + removed) as usize, inserted);
        assert_eq!(shadow, actual, "incorrect intermediate signal at {pos}");
        if reversed {
            assert_eq!(
                shadow
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len(),
                shadow.len()
            );
        }
        signals.push((pos, removed, added));
    }
    assert_eq!(shadow, new);
    assert_eq!(
        updated, kept,
        "refresh the original kept objects at their new positions"
    );
    for (pos, item) in kept {
        assert_eq!(
            store.item(pos as u32).unwrap(),
            item.upcast::<glib::Object>()
        );
    }
    signals
}

#[test]
fn shrinking_window_splices_use_the_original_positions_in_reverse() {
    let old: Vec<_> = (0..300).map(slot).collect();
    let new: Vec<_> = [0, 2, 3, 123, 124, 125, 126, 127]
        .into_iter()
        .chain(300..382)
        .map(slot)
        .collect();
    assert_eq!(
        replay(&old, &new, true),
        [(128, 172, 82), (4, 119, 0), (1, 1, 0)]
    );
    assert_eq!(
        replay(&old, &new, false),
        [(1, 1, 0), (3, 119, 0), (8, 172, 0), (8, 0, 82)]
    );
}

#[test]
fn narrowing_replays_every_publication_and_preserves_kept_objects() {
    let mut state = 0x77b3_45d2_8529_65f1u64;
    let mut draw = |limit: usize| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((state >> 32) as usize) % limit
    };
    let mut reversed = 0;
    for case in 0..768 {
        let len = draw(40);
        let mut old: Vec<_> = (0..len).map(slot).collect();
        let mut new: Vec<_> = old.iter().copied().filter(|_| draw(3) != 0).collect();
        match case % 6 {
            0 => new.extend((50..50 + draw(6)).map(slot)),
            1 => {
                // Independently shrinking runs and a fresh tail.
                new.truncate(new.len() / 2);
                new.extend((50..50 + draw(3)).map(slot));
            }
            2 => {
                // Reordered mail and insertions within the window.
                new.reverse();
                for i in 0..draw(5) {
                    let at = draw(new.len() + 1);
                    new.insert(at, slot(50 + i));
                }
            }
            3 if old.len() >= 2 => {
                // Ambiguous keys take the forward path.
                old[1] = old[0];
                new.push(old[0]);
            }
            4 if !new.is_empty() => {
                let last = new.pop().unwrap();
                new.insert(0, last);
            }
            5 => new = old.clone(),
            _ => {}
        }
        let (edits, _) = row_edits(&old, &new);
        let reverse = reverse_splices(&old, &new, &edits).is_some();
        let signals = replay(&old, &new, true);
        if reverse {
            reversed += 1;
            assert!(signals.windows(2).all(|p| p[0].0 > p[1].0));
            assert!(signals.iter().all(|&(_, removed, added)| removed >= added));
        } else {
            assert_eq!(signals, replay(&old, &new, false));
        }
    }
    assert!(reversed > 50 && reversed < 700);
}

#[test]
fn reversing_falls_back_for_moved_duplicated_or_growing_runs() {
    let old: Vec<_> = (0..12).map(slot).collect();
    for positions in [
        vec![0, 3, 6, 2],
        vec![0, 3, 6, 20, 20],
        vec![0, 20, 21, 2, 3],
    ] {
        let new: Vec<_> = positions.into_iter().map(slot).collect();
        let (edits, _) = row_edits(&old, &new);
        assert!(reverse_splices(&old, &new, &edits).is_none());
        assert_eq!(replay(&old, &new, true), replay(&old, &new, false));
    }
}
