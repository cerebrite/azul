//! The replay buffer itself: a bounded ring of encoded packets.
//!
//! Encoded packets are kept rather than raw frames, which is what makes a long
//! buffer affordable — two minutes of 1440p is tens of megabytes, not tens of
//! gigabytes.
//!
//! Eviction happens a whole group of pictures at a time. Dropping individual
//! packets from the front would leave the buffer starting on a frame that
//! references pictures no longer present, which no decoder can open.

use std::collections::VecDeque;

#[derive(Debug, Clone)]
pub struct StoredPacket {
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub is_keyframe: bool,
    /// Performance-counter time of the captured frame, in 100ns units. Video
    /// timestamps are frame indices, which say nothing about when a frame
    /// happened; this is what audio is aligned against.
    pub wall_100ns: i64,
}

impl StoredPacket {
    fn heap_size(&self) -> usize {
        self.data.len()
    }
}

/// A ring of encoded packets covering at least `target_duration` of content,
/// subject to a hard memory ceiling.
pub struct PacketRing {
    packets: VecDeque<StoredPacket>,
    /// Absolute index of `packets[0]`, so keyframe positions survive eviction.
    first_index: u64,
    /// Absolute indices of the keyframes still held.
    keyframes: VecDeque<u64>,
    timescale: u32,
    target_ticks: i64,
    byte_limit: usize,
    bytes: usize,
    /// Packets discarded because the memory ceiling was hit rather than the
    /// duration target. Worth surfacing: it means the buffer is shorter than
    /// the user asked for.
    evicted_for_memory: u64,
}

impl PacketRing {
    /// `timescale` is the unit of the packet timestamps, in ticks per second.
    pub fn new(timescale: u32, target_duration_secs: f64, byte_limit: usize) -> Self {
        Self {
            packets: VecDeque::new(),
            first_index: 0,
            keyframes: VecDeque::new(),
            timescale: timescale.max(1),
            target_ticks: (target_duration_secs * timescale.max(1) as f64) as i64,
            byte_limit,
            bytes: 0,
            evicted_for_memory: 0,
        }
    }

    pub fn push(&mut self, packet: StoredPacket) {
        // Until the first keyframe arrives there is nothing a decoder could
        // start from, so those packets are not worth keeping.
        if self.packets.is_empty() && !packet.is_keyframe {
            return;
        }

        let index = self.first_index + self.packets.len() as u64;
        if packet.is_keyframe {
            self.keyframes.push_back(index);
        }
        self.bytes += packet.heap_size();
        self.packets.push_back(packet);

        self.evict();
    }

    /// Drops leading groups of pictures that are no longer needed.
    fn evict(&mut self) {
        let Some(newest) = self.packets.back().map(|p| p.dts) else {
            return;
        };

        // Keep dropping whole groups while the one after the first still leaves
        // enough history behind it.
        while self.keyframes.len() >= 2 {
            let second = self.keyframes[1];
            let position = (second - self.first_index) as usize;
            let span = newest - self.packets[position].dts;

            let over_duration = span >= self.target_ticks;
            let over_memory = self.bytes > self.byte_limit;
            if !over_duration && !over_memory {
                break;
            }
            if over_memory && !over_duration {
                self.evicted_for_memory += position as u64;
            }

            self.drain_front(position);
        }
    }

    fn drain_front(&mut self, count: usize) {
        for _ in 0..count {
            if let Some(packet) = self.packets.pop_front() {
                self.bytes -= packet.heap_size();
            }
        }
        self.first_index += count as u64;
        while self
            .keyframes
            .front()
            .is_some_and(|&index| index < self.first_index)
        {
            self.keyframes.pop_front();
        }
    }

    /// The most recent `duration_secs` of content, starting at the newest
    /// keyframe that still covers the whole requested window.
    ///
    /// The clip may begin slightly earlier than asked: a decoder can only start
    /// at a keyframe, so the cut snaps backwards to one. Shorter keyframe
    /// intervals tighten this.
    pub fn snapshot(&self, duration_secs: f64) -> Vec<StoredPacket> {
        let Some(newest) = self.packets.back().map(|p| p.dts) else {
            return Vec::new();
        };
        let wanted = (duration_secs * self.timescale as f64) as i64;
        let cutoff = newest - wanted;

        // The last keyframe at or before the cutoff; failing that, the oldest
        // keyframe held, which is the most history available.
        let start = self
            .keyframes
            .iter()
            .rev()
            .find(|&&index| self.packets[(index - self.first_index) as usize].dts <= cutoff)
            .or_else(|| self.keyframes.front())
            .map(|&index| (index - self.first_index) as usize)
            .unwrap_or(0);

        self.packets.iter().skip(start).cloned().collect()
    }

    /// Packets covering the wall-clock range `from_100ns..=to_100ns`.
    ///
    /// Used when a clip has to include footage from after the hotkey was
    /// pressed, where "the last N seconds" is not the range wanted. As with
    /// [`snapshot`](Self::snapshot), the start snaps back to a keyframe.
    pub fn snapshot_range(&self, from_100ns: i64, to_100ns: i64) -> Vec<StoredPacket> {
        if self.packets.is_empty() {
            return Vec::new();
        }

        let start = self
            .keyframes
            .iter()
            .rev()
            .find(|&&index| {
                self.packets[(index - self.first_index) as usize].wall_100ns <= from_100ns
            })
            .or_else(|| self.keyframes.front())
            .map(|&index| (index - self.first_index) as usize)
            .unwrap_or(0);

        self.packets
            .iter()
            .skip(start)
            .take_while(|packet| packet.wall_100ns <= to_100ns)
            .cloned()
            .collect()
    }

    /// Wall-clock time of the newest packet held.
    pub fn newest_wall_100ns(&self) -> Option<i64> {
        self.packets.back().map(|p| p.wall_100ns)
    }

    /// Content currently held, in seconds.
    pub fn duration_secs(&self) -> f64 {
        match (self.packets.front(), self.packets.back()) {
            (Some(first), Some(last)) => (last.dts - first.dts) as f64 / self.timescale as f64,
            _ => 0.0,
        }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.packets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    pub fn evicted_for_memory(&self) -> u64 {
        self.evicted_for_memory
    }

    pub fn clear(&mut self) {
        self.packets.clear();
        self.keyframes.clear();
        self.bytes = 0;
        self.first_index = 0;
    }
}

/// One encoded audio frame.
#[derive(Debug, Clone)]
pub struct AudioPacket {
    pub data: Vec<u8>,
    /// Performance-counter time of the first sample, in 100ns units.
    pub wall_100ns: i64,
    /// Samples per channel this packet codes.
    pub frames: u32,
}

/// A ring of encoded audio.
///
/// Simpler than the video ring: every AAC frame decodes on its own, so there is
/// no group structure to preserve and eviction is purely by age.
pub struct AudioRing {
    packets: VecDeque<AudioPacket>,
    target_100ns: i64,
    bytes: usize,
    byte_limit: usize,
}

impl AudioRing {
    pub fn new(target_duration_secs: f64, byte_limit: usize) -> Self {
        Self {
            packets: VecDeque::new(),
            target_100ns: (target_duration_secs * 10_000_000.0) as i64,
            bytes: 0,
            byte_limit,
        }
    }

    pub fn push(&mut self, packet: AudioPacket) {
        self.bytes += packet.data.len();
        self.packets.push_back(packet);

        let Some(newest) = self.packets.back().map(|p| p.wall_100ns) else {
            return;
        };

        while let Some(front) = self.packets.front() {
            let too_old = newest - front.wall_100ns > self.target_100ns;
            if !too_old && self.bytes <= self.byte_limit {
                break;
            }
            // Keep at least one packet so the track never vanishes entirely.
            if self.packets.len() <= 1 {
                break;
            }
            if let Some(dropped) = self.packets.pop_front() {
                self.bytes -= dropped.data.len();
            }
        }
    }

    /// Every packet whose audio ends at or after `from_100ns`.
    pub fn since(&self, from_100ns: i64) -> Vec<AudioPacket> {
        self.packets
            .iter()
            .filter(|p| p.wall_100ns >= from_100ns)
            .cloned()
            .collect()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.packets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a stream at 60 ticks per second with a keyframe every `gop`
    /// frames, each packet a fixed size.
    fn fill(ring: &mut PacketRing, frames: i64, gop: i64, size: usize) {
        for i in 0..frames {
            ring.push(StoredPacket {
                data: vec![0u8; size],
                pts: i,
                dts: i,
                is_keyframe: i % gop == 0,
                wall_100ns: i * 166_667,
            });
        }
    }

    #[test]
    fn discards_packets_before_the_first_keyframe() {
        let mut ring = PacketRing::new(60, 10.0, usize::MAX);
        for i in 0..5 {
            ring.push(StoredPacket {
                data: vec![0; 10],
                pts: i,
                dts: i,
                is_keyframe: false,
                wall_100ns: i * 166_667,
            });
        }
        assert!(
            ring.is_empty(),
            "non-keyframes were kept with no keyframe to decode from"
        );
    }

    #[test]
    fn always_starts_on_a_keyframe_after_eviction() {
        let mut ring = PacketRing::new(60, 2.0, usize::MAX);
        fill(&mut ring, 600, 60, 100);
        let snapshot = ring.snapshot(2.0);
        assert!(snapshot.first().unwrap().is_keyframe);
    }

    #[test]
    fn keeps_at_least_the_requested_duration() {
        let mut ring = PacketRing::new(60, 5.0, usize::MAX);
        fill(&mut ring, 1200, 60, 100);
        assert!(
            ring.duration_secs() >= 5.0,
            "buffer held only {:.2}s",
            ring.duration_secs()
        );
    }

    /// The buffer is bounded: a long run must not grow without limit.
    #[test]
    fn eviction_bounds_the_buffer() {
        let mut ring = PacketRing::new(60, 5.0, usize::MAX);
        fill(&mut ring, 6000, 60, 100);
        // Five seconds of history plus at most one extra group.
        assert!(
            ring.duration_secs() <= 7.0,
            "{:.2}s held",
            ring.duration_secs()
        );
        assert!(ring.bytes() <= 7 * 60 * 100);
    }

    #[test]
    fn memory_ceiling_overrides_the_duration_target() {
        // Room for roughly two groups of pictures.
        let mut ring = PacketRing::new(60, 60.0, 60 * 100 * 2);
        fill(&mut ring, 600, 60, 100);
        assert!(ring.bytes() <= 60 * 100 * 3, "{} bytes held", ring.bytes());
        assert!(ring.evicted_for_memory() > 0);
    }

    #[test]
    fn snapshot_covers_the_requested_window() {
        let mut ring = PacketRing::new(60, 10.0, usize::MAX);
        fill(&mut ring, 600, 60, 100);
        let snapshot = ring.snapshot(3.0);
        let span = snapshot.last().unwrap().dts - snapshot.first().unwrap().dts;
        assert!(span >= 180, "snapshot spanned only {span} ticks");
        assert!(snapshot.first().unwrap().is_keyframe);
    }

    /// A range snapshot must still open on a keyframe and must not run past
    /// the end of the range.
    #[test]
    fn range_snapshots_are_bounded_and_decodable() {
        let mut ring = PacketRing::new(60, 20.0, usize::MAX);
        fill(&mut ring, 600, 60, 100);

        // Frames were stamped at 166_667 units apart, so this is roughly
        // frames 120 through 300.
        let from = 120 * 166_667;
        let to = 300 * 166_667;
        let snapshot = ring.snapshot_range(from, to);

        assert!(snapshot.first().unwrap().is_keyframe);
        assert!(snapshot.first().unwrap().wall_100ns <= from);
        assert!(snapshot.last().unwrap().wall_100ns <= to);
    }

    /// Asking for more than is held yields everything, not an error.
    #[test]
    fn snapshot_longer_than_the_buffer_returns_all_of_it() {
        let mut ring = PacketRing::new(60, 2.0, usize::MAX);
        fill(&mut ring, 300, 60, 100);
        let snapshot = ring.snapshot(60.0);
        assert_eq!(snapshot.len(), ring.len());
    }
}
