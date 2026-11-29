/// What a child wrote, numbered from 0, with the oldest let go of beyond a
/// limit so that a child no client reads cannot fill the keeper's memory.
#[derive(Debug)]
pub struct Buffer {
    first: u64,
    bytes: std::collections::VecDeque<u8>,
    limit: usize,
}

impl Buffer {
    pub fn new(limit: usize) -> Self {
        Self {
            first: 0,
            bytes: std::collections::VecDeque::new(),
            limit,
        }
    }

    pub fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        let over = self.bytes.len().saturating_sub(self.limit);
        if over > 0 {
            self.bytes.drain(..over);
            self.first += over as u64;
        }
    }

    /// The offset of the oldest byte still held.
    pub fn first(&self) -> u64 {
        self.first
    }

    /// The offset after the last byte written.
    pub fn end(&self) -> u64 {
        self.first + self.bytes.len() as u64
    }

    /// What is held from `from` on, and the offset it starts at: from the
    /// oldest byte held when `from` was let go of.
    pub fn from(&self, from: u64) -> (u64, Vec<u8>) {
        let start = from.clamp(self.first, self.end());
        let skip = (start - self.first) as usize;
        (start, self.bytes.iter().skip(skip).copied().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_written_is_read_from_any_offset_held() {
        let mut buffer = Buffer::new(100);
        buffer.push(b"hello ");
        buffer.push(b"world");
        assert_eq!(buffer.from(0), (0, b"hello world".to_vec()));
        assert_eq!(buffer.from(6), (6, b"world".to_vec()));
        assert_eq!(buffer.from(11), (11, Vec::new()));
        assert_eq!(buffer.from(99), (11, Vec::new()));
    }

    #[test]
    fn beyond_its_limit_the_oldest_bytes_are_let_go_of_and_offsets_keep_counting() {
        let mut buffer = Buffer::new(4);
        buffer.push(b"abcdef");
        assert_eq!(buffer.first(), 2);
        assert_eq!(buffer.end(), 6);
        assert_eq!(buffer.from(0), (2, b"cdef".to_vec()));
        buffer.push(b"g");
        assert_eq!(buffer.from(5), (5, b"fg".to_vec()));
    }
}
