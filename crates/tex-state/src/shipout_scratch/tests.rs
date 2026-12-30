use super::ShipoutScratchArena;
use crate::node::Node;

#[test]
fn reset_invalidates_ids_without_releasing_warmed_rows() {
    let mut arena = ShipoutScratchArena::default();
    let mark = arena.mark();
    let first = arena.begin_list();
    for _ in 0..64 {
        arena.push(first, Node::Penalty(1));
    }
    assert_eq!(
        arena.get(first).expect("first scratch row is live").len(),
        64
    );
    arena.reset(mark);
    assert!(arena.get(first).is_none());

    let second = arena.begin_list();
    for _ in 0..64 {
        arena.push(second, Node::Penalty(2));
    }
    assert_eq!(
        arena.get(second).expect("reused scratch row is live").len(),
        64
    );
    assert_ne!(first, second);
    assert_eq!(arena.high_water().0, 1);
}
