use super::{VideoDecoder, backend, ffmpeg};
use kinewright_core::MediaError;
use std::{
    env,
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub(super) struct Decoder {
    threads: usize,
    stream: Option<Stream>,
    cursor: Cursor,
}

enum Cursor {
    Seek,
    Next,
    Requested { offset: i64, pts: i64 },
}

struct Stream {
    child: Child,
    socket: UnixStream,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl VideoDecoder {
    pub(crate) fn with_preview_decoder(mut self, threads: usize) -> Result<Self, MediaError> {
        if env::var_os("KINEWRIGHT_DECODER").as_deref() != Some("smear".as_ref())
            || self.decoder.id() != ffmpeg::codec::Id::H264
        {
            return Ok(self);
        }
        if !self.s2.pair
            || self.decoder.has_b_frames()
            || self.decoder.format() != ffmpeg::format::Pixel::YUV420P
            || !self.decoder.width().is_multiple_of(2)
            || !self.decoder.height().is_multiple_of(2)
            || self.stream_time_base.numerator() != 1
            || self.stream_start != 0
        {
            return Err(backend(
                "Smear needs an unfragmented 8-bit YUV420 H.264 MP4 without B-frames, starting at zero",
            ));
        }
        self.smear = Some(Decoder {
            threads: threads.clamp(1, 16),
            stream: None,
            cursor: Cursor::Seek,
        });
        Ok(self)
    }
}

impl Decoder {
    pub(super) fn reset(&mut self) {
        self.cursor = Cursor::Seek;
    }

    pub(super) fn send(&mut self, packet: &ffmpeg::Packet) -> Result<(), MediaError> {
        let Some(pts) = packet
            .pts()
            .filter(|&pts| pts >= 0 && Some(pts) == packet.dts())
        else {
            return Err(backend("Smear requires decode-order timestamps"));
        };
        let offset = match self.cursor {
            Cursor::Seek if packet.is_key() && packet.position() >= 0 => packet.position() as i64,
            Cursor::Next => -1,
            _ => return Err(backend("Smear needs an indexed key frame after a seek")),
        };
        self.cursor = Cursor::Requested { offset, pts };
        Ok(())
    }

    pub(super) fn receive(
        &mut self,
        path: &Path,
        codec: &ffmpeg::decoder::Video,
        scale: i32,
        stop: Option<&AtomicBool>,
    ) -> Result<Option<ffmpeg::frame::Video>, MediaError> {
        let Cursor::Requested { offset, pts } = self.cursor else {
            return Ok(None);
        };
        let mut stream = if let Some(stream) = self.stream.take() {
            stream
        } else {
            crate::locator::before_decoder_open()?;
            let stream = Stream::start(path, self.threads)
                .map_err(|e| backend(format!("Cannot start Smear: {e}")))?;
            if env::var_os("KINEWRIGHT_TRACE").is_some() {
                eprintln!(
                    "Smear stream pid={} threads={}",
                    stream.child.id(),
                    self.threads
                );
            }
            stream
        };
        self.cursor = Cursor::Seek;
        let frame = stream.read(offset, pts, codec, scale, stop)?;
        self.stream = Some(stream);
        self.cursor = Cursor::Next;
        Ok(Some(frame))
    }
}

impl Stream {
    fn start(path: &Path, threads: usize) -> io::Result<Self> {
        let (socket, worker) = UnixStream::pair()?;
        socket.set_read_timeout(Some(Duration::from_millis(20)))?;
        socket.set_write_timeout(Some(Duration::from_millis(100)))?;
        let child = Command::new(env::current_exe()?.with_file_name("kinewright-smear"))
            .arg(path)
            .arg(threads.to_string())
            .stdin(OwnedFd::from(worker.try_clone()?))
            .stdout(OwnedFd::from(worker))
            .spawn()?;
        Ok(Self { child, socket })
    }

    fn read(
        &mut self,
        offset: i64,
        pts: i64,
        codec: &ffmpeg::decoder::Video,
        scale: i32,
        stop: Option<&AtomicBool>,
    ) -> Result<ffmpeg::frame::Video, MediaError> {
        self.socket
            .write_all(&offset.to_le_bytes())
            .map_err(|e| backend(format!("Smear request failed: {e}")))?;
        let (w, h) = (codec.width(), codec.height());
        let mut header = [0_u8; 32];
        let start = Instant::now();
        let mut read = |out: &mut [u8]| read_frame_bytes(&mut self.socket, out, start, stop);
        read(&mut header)?;
        let expected = [i64::from(scale), pts, i64::from(w), i64::from(h)];
        if header.as_chunks::<8>().0 != expected.map(i64::to_le_bytes) {
            return Err(backend(format!(
                "Smear timestamp or dimensions disagree at PTS {pts}"
            )));
        }
        let mut frame = ffmpeg::frame::Video::new(codec.format(), w, h);
        if frame.planes() != 3 {
            return Err(backend("Smear frame allocation failed"));
        }
        for plane in 0..3 {
            let stride = frame.stride(plane);
            let width = frame.plane_width(plane) as usize;
            let data = frame.data_mut(plane);
            if stride == width {
                read(data)?;
            } else {
                for row in data.chunks_exact_mut(stride) {
                    read(&mut row[..width])?;
                }
            }
        }
        frame.set_pts(Some(pts));
        frame.set_color_range(codec.color_range());
        frame.set_color_space(codec.color_space());
        frame.set_color_primaries(codec.color_primaries());
        frame.set_color_transfer_characteristic(codec.color_transfer_characteristic());
        if offset >= 0 && env::var_os("KINEWRIGHT_TRACE").is_some() {
            eprintln!(
                "Smear frame pts={pts} received_us={}",
                start.elapsed().as_micros()
            );
        }
        Ok(frame)
    }
}

fn read_frame_bytes(
    socket: &mut UnixStream,
    mut out: &mut [u8],
    start: Instant,
    stop: Option<&AtomicBool>,
) -> Result<(), MediaError> {
    while !out.is_empty() {
        if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(MediaError::Cancelled);
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(backend("Smear frame timed out"));
        }
        match socket.read(out) {
            Ok(0) => return Err(backend("Smear ended before the requested frame")),
            Ok(n) => out = &mut out[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(backend(format!("Smear frame read failed: {e}"))),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seek_requires_a_new_key_offset_and_one_ordered_timestamp_per_picture() {
        let mut decoder = Decoder {
            threads: 1,
            stream: None,
            cursor: Cursor::Next,
        };
        let mut packet = ffmpeg::Packet::empty();
        packet.set_position(2048);
        packet.set_pts(Some(512));
        packet.set_dts(Some(512));
        decoder.send(&packet).unwrap();
        assert!(matches!(
            decoder.cursor,
            Cursor::Requested {
                offset: -1,
                pts: 512
            }
        ));
        decoder.reset();
        assert!(decoder.send(&packet).is_err());
        packet.set_flags(ffmpeg::packet::Flags::KEY);
        packet.set_dts(Some(0));
        assert!(decoder.send(&packet).is_err());
        packet.set_dts(Some(512));
        decoder.send(&packet).unwrap();
        assert!(matches!(
            decoder.cursor,
            Cursor::Requested {
                offset: 2048,
                pts: 512
            }
        ));
        assert!(decoder.send(&packet).is_err());
    }

    #[test]
    fn a_cancelled_read_leaves_bytes_untouched_and_a_short_reply_is_an_error() {
        let (mut reader, mut worker) = UnixStream::pair().unwrap();
        worker.write_all(&[1, 2]).unwrap();
        drop(worker);
        let mut bytes = [0; 3];
        let stopped = AtomicBool::new(true);
        assert!(matches!(
            read_frame_bytes(&mut reader, &mut bytes, Instant::now(), Some(&stopped)),
            Err(MediaError::Cancelled)
        ));
        assert!(read_frame_bytes(&mut reader, &mut bytes, Instant::now(), None).is_err());
        assert_eq!(bytes, [1, 2, 0]);
    }

    #[test]
    fn cancellation_interrupts_a_read_from_a_silent_worker() {
        let (mut reader, _worker) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let stopped = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(60));
                stopped.store(true, Ordering::Release);
            });
            assert!(matches!(
                read_frame_bytes(&mut reader, &mut [0], Instant::now(), Some(&stopped)),
                Err(MediaError::Cancelled)
            ));
        });
    }
}
