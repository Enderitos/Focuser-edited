//! Three pieces per hand, with the top row stored in the low bits of each mask.
// Each nibble is one row of the piece, so straight pieces can be four cells long.
const SHAPES: [u16; 16] = [
    0x0001, 0x0003, 0x0011, 0x0007, 0x0111, 0x0033, 0x0013, 0x0023, 0x0031, 0x0032, 0x0027, 0x0063,
    0x0036, 0x0272, 0x000f, 0x1111,
];

#[derive(Default)]
pub(super) struct Blocks {
    cells: u64,
    hand: [u16; 3],
}

impl Blocks {
    pub(super) fn deal(&mut self, seed: u128) {
        self.hand =
            std::array::from_fn(|i| SHAPES[((seed >> (16 * i)) as u16 as usize) % SHAPES.len()]);
    }

    // Each slot has 64 possible top-left anchors. Preview and drop share these rules.
    fn placement(&self, target: usize) -> Option<u64> {
        let piece = *self.hand.get(target / 64)?;
        if piece == 0 {
            return None;
        }
        let origin = target % 64;
        let mut mask = 0;
        for tile in 0..16 {
            if piece & (1 << tile) == 0 {
                continue;
            }
            let col = origin % 8 + tile % 4;
            let row = origin / 8 + tile / 4;
            if col >= 8 || row >= 8 {
                return None;
            }
            mask |= 1u64 << (row * 8 + col);
        }
        (mask & self.cells == 0).then_some(mask)
    }

    pub(super) fn place(&mut self, target: usize, mut seed: impl FnMut() -> u128) -> bool {
        let Some(mask) = self.placement(target) else {
            return false;
        };
        self.cells |= mask;
        self.hand[target / 64] = 0;
        // Check both axes before clearing so intersections count in both directions.
        let mut clear = 0;
        for i in 0..8 {
            for line in [0xffu64 << (i * 8), 0x0101010101010101u64 << i] {
                if self.cells & line == line {
                    clear |= line;
                }
            }
        }
        self.cells &= !clear;
        if self.hand == [0; 3] {
            self.deal(seed());
        }
        if !(0..192).any(|target| self.placement(target).is_some()) {
            self.cells = 0;
            self.deal(seed());
        }
        true
    }

    pub(super) fn board(&self) -> Vec<bool> {
        (0..64).map(|i| self.cells & (1 << i) != 0).collect()
    }

    pub(super) fn pieces(&self) -> Vec<bool> {
        (0..48)
            .map(|i| self.hand[i / 16] & (1 << (i % 16)) != 0)
            .collect()
    }

    pub(super) fn legal(&self) -> Vec<bool> {
        (0..192).map(|i| self.placement(i).is_some()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_invalid_drop_keeps_hand_and_board() {
        let mut game = Blocks {
            cells: 1,
            hand: [3, 0x11, 1],
        };
        for invalid in [0, 7, 64 + 56, 192, usize::MAX] {
            assert!(!game.place(invalid, || 0));
        }
        assert_eq!(game.hand, [3, 0x11, 1]);
        assert_eq!(game.cells, 1);
        assert!(game.place(6, || 0));
        assert_eq!(game.cells, 0xc1);
        assert!(!game.place(1, || 0));
    }

    #[test]
    fn blocks_clear_cross_and_refill_after_last_piece() {
        let mut game = Blocks {
            cells: 0x01010101010101fe,
            hand: [1, 1, 1],
        };
        assert!(game.place(0, || 0));
        assert_eq!(game.cells, 0);
        assert!(game.place(65, || 0));
        assert_eq!(game.hand, [0, 0, 1]);
        assert!(game.place(130, || 0));
        assert_eq!(game.hand, [1; 3]);
        assert_eq!(game.cells, 6);
    }

    #[test]
    fn blocks_stuck_board_resets_and_all_shapes_fit() {
        let mut game = Blocks {
            cells: 0xaa55aa55aa55aa55,
            hand: [3, 0x11, 1],
        };
        assert!(game.place(129, || 0));
        assert_eq!(game.hand, [1; 3]);
        assert_eq!(game.cells, 0);
        for shape in SHAPES {
            game.hand = [shape, 0, 0];
            assert!(game.legal()[0]);
            assert_eq!(
                game.pieces().iter().filter(|x| **x).count(),
                shape.count_ones() as usize
            );
            assert_eq!(game.board().len(), 64);
        }
    }
}
