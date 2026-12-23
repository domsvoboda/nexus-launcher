//! Passive metering of a single, sequential updater asset body. It does not
//! authorize a transfer or change the reader's existing size/integrity checks.
use serde_json::{json, Value};
use std::{io::{self, Read}, sync::Mutex, time::{Duration, Instant}};

const SAMPLE: Duration = Duration::from_millis(500);
const RATE_LIFETIME: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(crate) struct Meter(Mutex<Option<Sample>>);

struct Sample {
    total: Option<u64>,
    received: u64,
    sample_at: Instant,
    sample_bytes: u64,
    rate: Option<u64>,
}

impl Meter {
    pub(crate) fn reader<'a, R: Read + 'a>(meter: Option<&'a Self>, input: R, total: Option<u64>) -> impl Read + 'a {
        Reader { input, meter, total: total.filter(|&n| n > 0), received: Some(0), started: None }
    }

    fn record(&self, received: u64, total: Option<u64>, started: Instant, now: Instant) {
        let Ok(mut state) = self.0.lock() else { return };
        let sample = state.get_or_insert(Sample { total, received: 0, sample_at: started, sample_bytes: 0, rate: None });
        sample.received = received;
        let elapsed = now.saturating_duration_since(sample.sample_at);
        if elapsed >= SAMPLE {
            let rate = u128::from(received - sample.sample_bytes) * 1_000_000_000 / elapsed.as_nanos();
            sample.rate = u64::try_from(rate).ok().filter(|&n| n > 0);
            sample.sample_at = now;
            sample.sample_bytes = received;
        }
    }

    fn clear(&self) {
        if let Ok(mut state) = self.0.lock() { *state = None; }
    }

    pub(super) fn view(&self, component_id: &str, now: Instant) -> Option<Value> {
        let state = self.0.lock().ok()?;
        let s = state.as_ref()?;
        let rate = s.rate.filter(|_| now.saturating_duration_since(s.sample_at) < RATE_LIFETIME);
        Some(json!({"componentId":component_id,"receivedBytes":s.received,"totalBytes":s.total,"bytesPerSecond":rate}))
    }
}

struct Reader<'a, R> {
    input: R,
    meter: Option<&'a Meter>,
    total: Option<u64>,
    received: Option<u64>,
    started: Option<Instant>,
}

impl<R: Read> Read for Reader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(meter) = self.meter else { return self.input.read(buf) };
        if buf.is_empty() { return self.input.read(buf); }
        let started = *self.started.get_or_insert_with(Instant::now);
        let result = self.input.read(buf);
        self.received = match result {
            Ok(n) if n > 0 => self.received.and_then(|total| total.checked_add(n as u64))
                .filter(|&received| self.total.is_none_or(|total| received < total)),
            _ => None,
        };
        if let Some(received) = self.received {
            meter.record(received, self.total, started, Instant::now());
        } else {
            // EOF, an error, or the final advertised byte ends the display,
            // even if the caller still needs to verify and apply the payload.
            meter.clear();
        }
        result
    }
}

impl<R> Drop for Reader<'_, R> {
    fn drop(&mut self) { if let Some(meter) = self.meter { meter.clear(); } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_uses_a_monotonic_window_and_expires_when_no_bytes_arrive() {
        let meter = Meter::default();
        let start = Instant::now();
        meter.record(1024, Some(8192), start, start);
        assert!(meter.view("backend", start).unwrap()["bytesPerSecond"].is_null());
        let half = start + Duration::from_millis(500);
        meter.record(2048, Some(8192), start, half);
        let status = meter.view("backend", half).unwrap();
        assert_eq!(status["receivedBytes"], 2048);
        assert_eq!(status["totalBytes"], 8192);
        assert_eq!(status["bytesPerSecond"], 4096);
        let next = half + Duration::from_secs(1);
        meter.record(3072, Some(8192), start, next);
        assert_eq!(meter.view("backend", next).unwrap()["bytesPerSecond"], 1024);
        assert!(meter.view("backend", next + RATE_LIFETIME).unwrap()["bytesPerSecond"].is_null());
    }

    #[test]
    fn meter_preserves_reader_bytes_and_clears_on_size_eof_error_and_drop() {
        let meter = Meter::default();
        let state = || meter.view("launcher", Instant::now());
        let mut reader = Meter::reader(Some(&meter), b"foobar!".as_slice(), Some(6));
        let mut chunk = [0; 3];
        reader.read_exact(&mut chunk).unwrap();
        assert_eq!(&chunk, b"foo");
        assert_eq!(state().unwrap()["receivedBytes"], 3);
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        assert!(state().is_some());
        reader.read_exact(&mut chunk).unwrap();
        assert_eq!(&chunk, b"bar");
        assert!(state().is_none());
        assert_eq!(reader.read(&mut chunk).unwrap(), 1, "trailing data still reaches the verifier");
        assert!(state().is_none());
        drop(reader);

        for error in [false, true] {
            let more = if error { Err(io::Error::other("fixture read error")) } else { Ok(0) };
            let mut chunks = [Ok(2), more].into_iter();
            let source = move |_: &mut [u8]| chunks.next().unwrap();
            struct Chunks<F>(F);
            impl<F: FnMut(&mut [u8]) -> io::Result<usize>> Read for Chunks<F> {
                fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> { (self.0)(buf) }
            }
            let mut reader = Meter::reader(Some(&meter), Chunks(source), None);
            reader.read_exact(&mut chunk[..2]).unwrap();
            assert!(state().unwrap()["totalBytes"].is_null());
            assert_eq!(reader.read(&mut chunk).is_err(), error);
            assert!(state().is_none());
        }

        let mut reader = Meter::reader(Some(&meter), b"x".as_slice(), Some(2));
        assert_eq!(reader.read(&mut chunk).unwrap(), 1);
        assert!(state().is_some());
        drop(reader);
        assert!(state().is_none());
    }
}
