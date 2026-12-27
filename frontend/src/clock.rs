//! The server's clock. Every timestamp shown comes from regency, so "now" has
//! to be regency's too: on a computer whose clock is wrong, a report just
//! received read "in 6 min". Read from the `date` header of api's responses.

use std::cell::Cell;

use tonic::body::Body;
use tonic::codegen::{Context, Future, Pin, Poll, Service, http};
use tonic_web_wasm_client::{Client, Error, ResponseBody};

/// `date` counts whole seconds, and a proxy may refresh it a little late.
const DATE_PRECISION_MS: f64 = 2_000.0;
/// Offset changes smaller than this do not redraw relative times.
const VISIBLE_MS: f64 = 1_000.0;

thread_local! {
    /// Server time minus browser time, in ms.
    static OFFSET: Cell<f64> = const { Cell::new(0.0) };
}

/// The server's time, in Unix ms (the browser's until api answers).
pub fn now() -> f64 {
    js_sys::Date::now() + OFFSET.get()
}

/// The offset, moved only as far as a response proves it wrong, so that a
/// correct clock is left alone and time does not jitter. `sent` and
/// `received` are browser times around the request, `date` the server's in
/// between.
fn corrected(offset: f64, sent: f64, received: f64, date: f64) -> f64 {
    let (low, high) = (date - received, date + DATE_PRECISION_MS - sent);
    // NaN (unreadable date), or the browser's clock was set back meanwhile
    if low.is_nan() || low > high {
        return offset;
    }
    offset.clamp(low, high)
}

fn observe(sent: f64, date: &str) {
    let before = OFFSET.get();
    let after = corrected(before, sent, js_sys::Date::now(), js_sys::Date::parse(date));
    OFFSET.set(after);
    if (after - before).abs() >= VISIBLE_MS {
        crate::ux::refresh_now();
    }
}

/// The gRPC-Web client, reading the server's time from each response.
#[derive(Clone)]
pub struct ClockedClient(pub Client);

impl Service<http::Request<Body>> for ClockedClient {
    type Response = http::Response<ResponseBody>;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>>>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<Body>) -> Self::Future {
        let sent = js_sys::Date::now();
        let answer = self.0.call(request);
        Box::pin(async move {
            let response = answer.await?;
            if let Some(date) = response.headers().get(http::header::DATE)
                && let Ok(date) = date.to_str()
            {
                observe(sent, date);
            }
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A response whose request left at `sent` and took 100 ms, from a
    /// server `ahead` ms ahead of the browser.
    fn after(offset: f64, sent: f64, ahead: f64) -> f64 {
        let date = ((sent + 50.0 + ahead) / 1_000.0).floor() * 1_000.0;
        corrected(offset, sent, sent + 100.0, date)
    }

    #[test]
    fn a_correct_clock_is_left_alone() {
        for ms in (0..5_000).step_by(37) {
            assert_eq!(after(0.0, 1_000_000.0 + ms as f64, 0.0), 0.0);
        }
    }

    #[test]
    fn a_wrong_clock_is_corrected_either_way() {
        for ahead in [384_000.0, -384_000.0] {
            let mut offset = 0.0;
            for i in 0..50 {
                offset = after(offset, 1_000_000.0 + i as f64 * 1_337.0, ahead);
                assert!((offset - ahead).abs() <= 2_100.0, "{offset} for {ahead}");
            }
        }
    }

    #[test]
    fn the_correction_goes_away_once_the_clock_is_set() {
        assert!(after(384_000.0, 1_000_000.0, 0.0).abs() <= 2_100.0);
    }

    #[test]
    fn unusable_answers_change_nothing() {
        assert_eq!(corrected(5.0, 0.0, 100.0, f64::NAN), 5.0);
        // set back by an hour while waiting for the answer
        assert_eq!(corrected(5.0, 3_600_000.0, 0.0, 3_600_000.0), 5.0);
    }
}
