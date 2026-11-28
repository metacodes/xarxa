//! The sender's advisory SACK scoreboard (RFC 2018).
use crate::wire::TcpSeqNumber;

/// Blocks are ordered by their distance from the cumulative ACK. A full
/// scoreboard keeps the nearest blocks, where fast retransmission starts.
#[derive(Debug, Default)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub(super) struct Scoreboard {
    blocks: heapless::Vec<(u32, u32), 4>,
    recover: Option<TcpSeqNumber>,
}

impl Scoreboard {
    pub(super) fn update(&mut self, ack: TcpSeqNumber, outstanding: usize, options: &[u8]) {
        let base = ack.0 as u32;
        let distance = |n: u32| n.wrapping_sub(base) as usize;
        // A cumulative ACK inside an old block supersedes that report. The
        // receiver may have discarded the data it previously reported.
        self.blocks.retain(|&(left, right)| {
            distance(left) > 0 && distance(left) < distance(right) && distance(right) <= outstanding
        });
        for pair in options.chunks_exact(8) {
            let mut left = u32::from_be_bytes(pair[..4].try_into().unwrap());
            let mut right = u32::from_be_bytes(pair[4..].try_into().unwrap());
            if distance(left) == 0 || distance(left) >= distance(right) || distance(right) > outstanding {
                continue;
            }
            let i = self.blocks.partition_point(|&(_, end)| distance(end) < distance(left));
            while let Some(&(start, end)) = self.blocks.get(i) {
                if distance(start) > distance(right) {
                    break;
                }
                if distance(start) < distance(left) {
                    left = start;
                }
                if distance(end) > distance(right) {
                    right = end;
                }
                self.blocks.remove(i);
            }
            if i == self.blocks.capacity() {
                continue;
            }
            if self.blocks.is_full() {
                self.blocks.pop();
            }
            let _ = self.blocks.insert(i, (left, right));
        }
    }

    pub(super) fn enter_recovery(&mut self, high: TcpSeqNumber) {
        if !self.blocks.is_empty() {
            self.recover = Some(high);
        }
    }

    pub(super) fn partial_ack(&mut self, ack: TcpSeqNumber) -> bool {
        if self.recover.is_some_and(|high| ack < high) {
            return true;
        }
        self.recover = None;
        false
    }

    /// The missing bytes before the first selectively acknowledged range.
    pub(super) fn first_hole(&self, ack: TcpSeqNumber, limit: usize) -> usize {
        self.blocks
            .first()
            .map_or(limit, |&(left, _)| limit.min(left.wrapping_sub(ack.0 as u32) as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_and_trim_blocks_across_sequence_wrap() {
        let base = TcpSeqNumber(-20);
        let mut board = Scoreboard::default();
        let mut add = |start: usize, end: usize| {
            let mut pair = [0; 8];
            pair[..4].copy_from_slice(&(base + start).0.to_be_bytes());
            pair[4..].copy_from_slice(&(base + end).0.to_be_bytes());
            board.update(base, 100, &pair);
        };
        for (left, right) in [(60, 70), (40, 50), (80, 90), (20, 30), (10, 15), (15, 23), (92, 120)] {
            add(left, right);
        }
        assert_eq!(board.first_hole(base, 100), 10);
        assert_eq!(board.blocks.len(), 3);
        assert_eq!(board.blocks[0], ((base + 10).0 as u32, (base + 30).0 as u32));
        assert_eq!(board.blocks[2], ((base + 60).0 as u32, (base + 70).0 as u32));
        board.enter_recovery(base + 100);
        let ack = base + 30;
        board.update(ack, 70, &[]);
        assert!(board.partial_ack(ack));
        assert_eq!(board.first_hole(ack, 100), 10);
        assert!(!board.partial_ack(base + 100));
    }
}
