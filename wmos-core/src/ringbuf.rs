//! Fixed-capacity, zero-allocation byte ring buffer for cross-arch drivers.
//!
//! Designed for UART RX/TX FIFOs, PTYs, kernel pipes, and PCM audio streams on
//! both `x86_64` and `aarch64` without heap allocation or hardware division.

/// Fixed-capacity FIFO byte ring buffer holding up to `N` bytes with zero wasted slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteRing<const N: usize> {
    buf: [u8; N],
    head: usize,
    tail: usize,
    len: usize,
}

impl<const N: usize> ByteRing<N> {
    /// Creates an empty `ByteRing` suitable for `static` kernel initialization.
    pub const fn new() -> Self {
        Self {
            buf: [0u8; N],
            head: 0,
            tail: 0,
            len: 0,
        }
    }

    /// Returns the total fixed capacity in bytes.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Returns the number of unread bytes currently stored in the ring.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns the remaining writable capacity in bytes.
    pub const fn free_space(&self) -> usize {
        N - self.len
    }

    /// Returns `true` when the ring contains zero bytes.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns `true` when the ring has reached full capacity (`len == N`).
    pub const fn is_full(&self) -> bool {
        self.len == N
    }

    /// Resets the ring buffer to empty without zeroing backing storage.
    pub fn clear(&mut self) {
        self.head = 0;
        self.tail = 0;
        self.len = 0;
    }

    /// Pushes a single byte into the back of the ring.
    ///
    /// Returns `true` on success, or `false` if the ring is full (or `N == 0`).
    pub fn push(&mut self, byte: u8) -> bool {
        if self.len == N {
            return false;
        }
        self.buf[self.tail] = byte;
        self.tail = if self.tail + 1 == N { 0 } else { self.tail + 1 };
        self.len += 1;
        true
    }

    /// Pushes a single byte, overwriting the oldest byte if the ring is full.
    ///
    /// No-op when `N == 0`.
    pub fn push_overwrite(&mut self, byte: u8) {
        if N == 0 {
            return;
        }
        if self.len == N {
            self.buf[self.tail] = byte;
            let next = if self.tail + 1 == N { 0 } else { self.tail + 1 };
            self.tail = next;
            self.head = next;
        } else {
            let _ = self.push(byte);
        }
    }

    /// Pops and returns the oldest byte from the front of the ring.
    pub fn pop(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let byte = self.buf[self.head];
        self.head = if self.head + 1 == N { 0 } else { self.head + 1 };
        self.len -= 1;
        Some(byte)
    }

    /// Peeks at the oldest byte without removing it.
    pub fn peek(&self) -> Option<u8> {
        if self.len == 0 {
            None
        } else {
            Some(self.buf[self.head])
        }
    }

    /// Appends as many bytes from `data` as fit into `free_space()`.
    ///
    /// Returns the number of bytes actually written.
    pub fn write_slice(&mut self, data: &[u8]) -> usize {
        let to_write = data.len().min(self.free_space());
        if to_write == 0 {
            return 0;
        }
        let first = to_write.min(N - self.tail);
        self.buf[self.tail..self.tail + first].copy_from_slice(&data[..first]);
        let second = to_write - first;
        if second > 0 {
            self.buf[..second].copy_from_slice(&data[first..to_write]);
            self.tail = second;
        } else if self.tail + first == N {
            self.tail = 0;
        } else {
            self.tail += first;
        }
        self.len += to_write;
        to_write
    }

    /// Reads up to `out.len()` bytes from the front of the ring into `out`.
    ///
    /// Returns the number of bytes actually read and consumed.
    pub fn read_slice(&mut self, out: &mut [u8]) -> usize {
        let to_read = out.len().min(self.len);
        if to_read == 0 {
            return 0;
        }
        let first = to_read.min(N - self.head);
        out[..first].copy_from_slice(&self.buf[self.head..self.head + first]);
        let second = to_read - first;
        if second > 0 {
            out[first..to_read].copy_from_slice(&self.buf[..second]);
            self.head = second;
        } else if self.head + first == N {
            self.head = 0;
        } else {
            self.head += first;
        }
        self.len -= to_read;
        to_read
    }

    /// Copies up to `out.len()` bytes from the front without consuming them.
    pub fn peek_slice(&self, out: &mut [u8]) -> usize {
        let to_read = out.len().min(self.len);
        if to_read == 0 {
            return 0;
        }
        let first = to_read.min(N - self.head);
        out[..first].copy_from_slice(&self.buf[self.head..self.head + first]);
        let second = to_read - first;
        if second > 0 {
            out[first..to_read].copy_from_slice(&self.buf[..second]);
        }
        to_read
    }

    /// Discards up to `count` oldest bytes without copying them out.
    pub fn discard(&mut self, count: usize) -> usize {
        let to_drop = count.min(self.len);
        if to_drop == 0 {
            return 0;
        }
        let first = to_drop.min(N - self.head);
        let second = to_drop - first;
        if second > 0 {
            self.head = second;
        } else if self.head + first == N {
            self.head = 0;
        } else {
            self.head += first;
        }
        self.len -= to_drop;
        to_drop
    }
}

impl<const N: usize> Default for ByteRing<N> {
    fn default() -> Self {
        Self::new()
    }
}
