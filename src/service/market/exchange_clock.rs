//! An exchange's own clock, as far as this machine can tell it.
//!
//! Every signed request carries a timestamp, and every one of these exchanges refuses a timestamp
//! that is too far from its own server's clock: Bybit answers `retCode` 10002 even for a stamp a
//! second ahead of its server, whatever `recv_window` says. A computer whose clock is off by a
//! second therefore cannot sign anything, which is why requests are stamped with the exchange's
//! clock rather than this machine's.
//!
//! Each exchange publishes its time on a public, unsigned endpoint; the offset between it and this
//! machine's clock is learned there, kept per host for [`TTL`], and dropped when this machine's
//! clock is set under it (a hand-set clock or a network correction makes an offset describe a
//! clock that no longer exists). A machine that cannot be told signs with its own clock, as it
//! always did, and the exchange's answer says what went wrong.

use crate::service::net::http;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a learned offset is trusted before it is learned again.
pub const TTL: Duration = Duration::from_secs(600);

/// How far behind the learned server time a request is stamped. The exchanges refuse a timestamp
/// ahead of their whole second, and a stamp behind by this much is always accepted: the receive
/// windows allow far more.
pub const GUARD_MS: i64 = 1_000;

/// How far this machine's clock may move without the offset being learned again. Kept below
/// [`GUARD_MS`], so a tolerated jump still leaves the stamp behind the server, never ahead of it.
const JUMP_MS: i64 = 500;

/// One host's offset: its exchange has its own server, and so has its testnet.
struct Learnt {
    host: String,
    offset_ms: i64,
    at: Instant,
    local_ms: i64,
}

static OFFSETS: Mutex<Vec<Learnt>> = Mutex::new(Vec::new());

/// This machine's clock plus the offset learned from `host`, or `None` before an answer and when
/// the time endpoint could not be asked.
pub fn server_now_ms(host: &str, time_url: &str, parse: fn(&str) -> Option<i64>) -> Option<i64> {
    let now = Instant::now();
    let offset = fresh_offset(host, now).or_else(|| learn(host, time_url, parse))?;
    Some(crate::clock::now_ms() + offset)
}

/// Whether a learned offset still describes this machine's clock: the clock must have moved by the
/// time that passed since it was learned, no more and no less.
pub fn offset_still_describes(local_now: i64, learned_local: i64, elapsed_ms: i64) -> bool {
    (local_now - learned_local - elapsed_ms).abs() <= JUMP_MS
}

fn fresh_offset(host: &str, now: Instant) -> Option<i64> {
    let offsets = OFFSETS.lock().ok()?;
    let learnt = offsets.iter().find(|learnt| learnt.host == host)?;
    if now.saturating_duration_since(learnt.at) >= TTL {
        return None;
    }
    let elapsed = now.saturating_duration_since(learnt.at).as_millis() as i64;
    offset_still_describes(crate::clock::now_ms(), learnt.local_ms, elapsed)
        .then_some(learnt.offset_ms)
}

/// Asks the exchange what its clock says and keeps the difference from this machine's. A failure
/// is not an error of the request that asked: the caller then signs with the local clock.
fn learn(host: &str, time_url: &str, parse: fn(&str) -> Option<i64>) -> Option<i64> {
    let body = http::get_text(time_url, &[], http::Retry::Transient).ok()?;
    let server_ms = parse(&body)?;
    let local_ms = crate::clock::now_ms();
    let offset_ms = server_ms - local_ms;
    if let Ok(mut offsets) = OFFSETS.lock() {
        offsets.retain(|learnt| learnt.host != host);
        offsets.push(Learnt {
            host: host.to_owned(),
            offset_ms,
            at: Instant::now(),
            local_ms,
        });
    }
    Some(offset_ms)
}

/// The timestamp a request is signed with: the exchange's clock less the guard, or this machine's
/// own clock when the exchange's has not been read.
pub fn stamp(server_ms: Option<i64>, local_ms: i64) -> i64 {
    server_ms.map_or(local_ms, |server| server - GUARD_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_stamped_behind_the_server_and_never_in_its_future() {
        // The exchange's own clock, less the guard.
        assert_eq!(stamp(Some(1_000_000), 1_000_500), 1_000_000 - GUARD_MS);
        // Never told: this machine's clock.
        assert_eq!(stamp(None, 1_000_500), 1_000_500);
        assert!(GUARD_MS > 0);
        assert!(
            JUMP_MS < GUARD_MS,
            "a tolerated jump stays inside the guard"
        );
    }

    #[test]
    fn a_clock_set_under_a_learned_offset_means_the_offset_is_learned_again() {
        assert!(offset_still_describes(1_000_000, 1_000_000, 0));
        assert!(offset_still_describes(1_060_000, 1_000_000, 60_000));
        assert!(!offset_still_describes(1_000_000 + 3_600_000, 1_000_000, 0));
        assert!(!offset_still_describes(1_000_000 - 5_500_000, 1_000_000, 0));
        assert!(offset_still_describes(1_000_000 + 100, 1_000_000, 0));
        assert!(!offset_still_describes(
            1_000_000 + JUMP_MS + 1,
            1_000_000,
            0
        ));
    }
}
