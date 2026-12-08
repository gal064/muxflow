//! The host's side of a connection, deflated: one raw deflate stream of the
//! usual length-prefixed frames for the whole connection, which the client
//! inflates in front of its frame parser.
//!
//! One stream rather than a frame at a time: terminal output arrives in small
//! frames that only shrink against what came before them. Only the host's
//! side: the client's is keystrokes and small requests.

use std::io::{self, BufRead, Read};

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

/// The output buffer a deflater keeps between frames. A large frame grows it
/// for that frame only, so an idle connection does not hold on to it.
const KEPT_OUTPUT_BYTES: usize = 64 * 1024;

/// Deflates a connection's frames into one stream.
///
/// A frame given to [`FrameDeflater::frame`] may stay inside the encoder until
/// [`FrameDeflater::flush`], so the writer flushes whenever it has nothing
/// more queued: a frame never waits for a later one to be readable, and frames
/// written back to back share a flush.
pub struct FrameDeflater {
    compress: Compress,
    output: Vec<u8>,
    unflushed: bool,
}

impl Default for FrameDeflater {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDeflater {
    /// Level 1: the stream is mostly text, which shrinks to about a third even
    /// at the fastest level, and the writer must not become the bottleneck.
    pub fn new() -> Self {
        Self {
            compress: Compress::new(Compression::fast(), false),
            output: Vec::new(),
            unflushed: false,
        }
    }

    /// Adds one encoded frame to the stream. Answers what to write now, which
    /// is often nothing.
    pub fn frame(&mut self, frame: &[u8]) -> io::Result<&[u8]> {
        self.clear_output();
        self.run(frame, FlushCompress::None)?;
        self.unflushed |= !frame.is_empty();
        Ok(&self.output)
    }

    /// Ends what was given so far on a sync flush, so the reader can decode
    /// every frame up to here. Answers what to write: nothing when everything
    /// is already flushed.
    pub fn flush(&mut self) -> io::Result<&[u8]> {
        self.clear_output();
        if std::mem::take(&mut self.unflushed) {
            self.run(&[], FlushCompress::Sync)?;
        }
        Ok(&self.output)
    }

    fn clear_output(&mut self) {
        self.output.clear();
        self.output.shrink_to(KEPT_OUTPUT_BYTES);
    }

    fn run(&mut self, mut input: &[u8], flush: FlushCompress) -> io::Result<()> {
        loop {
            self.output.reserve(input.len() / 2 + 64);
            let before = self.compress.total_in();
            self.compress
                .compress_vec(input, &mut self.output, flush)
                .map_err(io::Error::other)?;
            input = &input[(self.compress.total_in() - before) as usize..];
            // Room left in the output means deflate had nothing more to say:
            // a full buffer may be holding back the rest of a flush.
            if input.is_empty() && self.output.len() < self.output.capacity() {
                return Ok(());
            }
        }
    }
}

/// Reads the host's side of a connection: plain until [`HostStream::inflate`],
/// a deflate stream after it.
///
/// The switch is made between two frames, after the ServerHello, on bytes the
/// inner reader may already hold: which is why this wraps a `BufRead` rather
/// than being put in front of one.
pub struct HostStream<R> {
    inner: R,
    inflate: Option<Decompress>,
}

impl<R: BufRead> HostStream<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            inflate: None,
        }
    }

    /// Everything from here on is one deflate stream: the ServerHello said so.
    pub fn inflate(&mut self) {
        self.inflate = Some(Decompress::new(false));
    }
}

impl<R: BufRead> Read for HostStream<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let Some(inflate) = &mut self.inflate else {
            return self.inner.read(buffer);
        };
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let input = self.inner.fill_buf()?;
            if input.is_empty() {
                // The host closed; a frame cut short says so to the parser.
                return Ok(0);
            }
            let (read_before, written_before) = (inflate.total_in(), inflate.total_out());
            let status = inflate
                .decompress(input, buffer, FlushDecompress::None)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            let read = (inflate.total_in() - read_before) as usize;
            let written = (inflate.total_out() - written_before) as usize;
            self.inner.consume(read);
            if written > 0 || status == Status::StreamEnd {
                return Ok(written);
            }
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the host's deflate stream stopped making progress",
                ));
            }
            // Only a flush marker or a block header so far: read on.
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Cursor};

    use super::*;
    use crate::{encode_frame, envelope, read_frame_sync, v1};

    fn frame(text: &str) -> Vec<u8> {
        encode_frame(&envelope(
            7,
            0,
            v1::envelope::Payload::Request(v1::Request {
                scope: text.into(),
                ..Default::default()
            }),
        ))
        .unwrap()
    }

    fn scope(envelope: v1::Envelope) -> String {
        match envelope.payload {
            Some(v1::envelope::Payload::Request(request)) => request.scope,
            other => panic!("not a request: {other:?}"),
        }
    }

    #[test]
    fn a_flushed_frame_is_readable_before_the_next_one_is_written() {
        let mut deflater = FrameDeflater::new();
        let mut wire = deflater.frame(&frame("first")).unwrap().to_vec();
        wire.extend_from_slice(deflater.flush().unwrap());
        let mut stream = HostStream::new(Cursor::new(wire));
        stream.inflate();
        assert_eq!(
            scope(read_frame_sync(&mut stream).unwrap().unwrap()),
            "first"
        );
    }

    #[test]
    fn frames_written_back_to_back_share_one_flush_and_all_arrive() {
        let mut deflater = FrameDeflater::new();
        let mut wire = Vec::new();
        let texts: Vec<String> = (0..200)
            .map(|n| format!("line {n} {}", "x".repeat(n * 13)))
            .collect();
        for text in &texts {
            wire.extend_from_slice(deflater.frame(&frame(text)).unwrap());
        }
        wire.extend_from_slice(deflater.flush().unwrap());
        assert!(
            deflater.flush().unwrap().is_empty(),
            "nothing left to flush"
        );
        let plain: usize = texts.iter().map(|text| frame(text).len()).sum();
        assert!(wire.len() < plain / 4, "{} of {plain} bytes", wire.len());
        let mut stream = HostStream::new(BufReader::with_capacity(5, Cursor::new(wire)));
        stream.inflate();
        for text in &texts {
            assert_eq!(&scope(read_frame_sync(&mut stream).unwrap().unwrap()), text);
        }
        assert!(read_frame_sync(&mut stream).unwrap().is_none());
    }

    #[test]
    fn the_reader_switches_on_bytes_it_already_holds() {
        // The hello and the first deflated frame arrive in one read.
        let mut deflater = FrameDeflater::new();
        let mut wire = frame("hello");
        wire.extend_from_slice(deflater.frame(&frame("after")).unwrap());
        wire.extend_from_slice(deflater.flush().unwrap());
        let mut stream = HostStream::new(BufReader::new(Cursor::new(wire)));
        assert_eq!(
            scope(read_frame_sync(&mut stream).unwrap().unwrap()),
            "hello"
        );
        stream.inflate();
        assert_eq!(
            scope(read_frame_sync(&mut stream).unwrap().unwrap()),
            "after"
        );
    }

    #[test]
    fn a_frame_larger_than_the_kept_buffer_goes_through_whole() {
        // Random letters barely shrink, so the output outgrows what `run`
        // reserves at first and the buffer must be given back afterwards.
        let mut deflater = FrameDeflater::new();
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let large: String = (0..400_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                char::from(b'!' + (state % 94) as u8)
            })
            .collect();
        let mut wire = deflater.frame(&frame(&large)).unwrap().to_vec();
        assert!(wire.len() > large.len() / 2, "{} bytes", wire.len());
        wire.extend_from_slice(deflater.flush().unwrap());
        assert!(deflater.output.capacity() <= KEPT_OUTPUT_BYTES);
        wire.extend_from_slice(deflater.frame(&frame("small")).unwrap());
        wire.extend_from_slice(deflater.flush().unwrap());
        let mut stream = HostStream::new(BufReader::new(Cursor::new(wire)));
        stream.inflate();
        assert_eq!(scope(read_frame_sync(&mut stream).unwrap().unwrap()), large);
        assert_eq!(
            scope(read_frame_sync(&mut stream).unwrap().unwrap()),
            "small"
        );
    }

    /// A pipe that holds only what the host has written so far: a read past
    /// it would block, which here is an error.
    struct Pipe(
        std::rc::Rc<std::cell::RefCell<std::collections::VecDeque<u8>>>,
        u64,
    );

    impl Read for Pipe {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let mut queue = self.0.borrow_mut();
            if queue.is_empty() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.1 ^= self.1 << 13;
            self.1 ^= self.1 >> 7;
            self.1 ^= self.1 << 17;
            let piece = 1 + (self.1 % 700) as usize;
            let count = buffer.len().min(queue.len()).min(piece);
            for (slot, byte) in buffer.iter_mut().zip(queue.drain(..count)) {
                *slot = byte;
            }
            Ok(count)
        }
    }

    #[test]
    fn every_flushed_frame_is_readable_without_waiting_for_more() {
        let queue = std::rc::Rc::new(std::cell::RefCell::new(std::collections::VecDeque::new()));
        let mut stream =
            HostStream::new(BufReader::new(Pipe(queue.clone(), 0x1234_5678_9abc_def1)));
        stream.inflate();
        let mut deflater = FrameDeflater::new();
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let words = [
            "\x1b[32m+",
            "fn",
            "let",
            "0x",
            "\x1b[0m",
            "self",
            "match",
            "=>",
            "\n",
        ];
        for batch in 0..1000 {
            let texts: Vec<String> = (0..1 + next(8))
                .map(|_| {
                    let bound = if next(4) == 0 { 30_000 } else { 400 };
                    let length = 1 + next(bound);
                    (0..length)
                        .map(|_| {
                            if next(3) == 0 {
                                char::from(b'!' + next(94) as u8).to_string()
                            } else {
                                let word = next(words.len() as u64) as usize;
                                words[word].to_owned()
                            }
                        })
                        .collect()
                })
                .collect();
            for text in &texts {
                let wire = deflater.frame(&frame(text)).unwrap().to_vec();
                queue.borrow_mut().extend(wire);
            }
            let wire = deflater.flush().unwrap().to_vec();
            queue.borrow_mut().extend(wire);
            for (index, text) in texts.iter().enumerate() {
                let read = read_frame_sync(&mut stream).unwrap_or_else(|error| {
                    panic!("batch {batch}, frame {index} of {}: {error}", texts.len())
                });
                assert_eq!(&scope(read.unwrap()), text);
            }
        }
    }

    #[test]
    fn a_corrupt_stream_is_an_error_not_a_frame() {
        let mut stream = HostStream::new(Cursor::new(vec![0xff; 64]));
        stream.inflate();
        assert!(read_frame_sync(&mut stream).is_err());
    }
}
