use crate::state::Measurement;
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug)]
pub struct Estimate(u128, u128);

pub fn estimate(sample: &Measurement) -> Estimate {
    let bytes = u128::from(sample.bytes.max(1));
    let headers = u128::from(sample.headers_us);
    let body = u128::from(sample.body_us);
    // Compare 3*headers + 1_000_000*body/bytes without multiplying the two ratios.
    Estimate(
        3 * headers + 1_000_000 * body / bytes,
        1_000_000 * body % bytes,
    )
    .with_denominator(bytes)
}

impl Estimate {
    fn with_denominator(self, denominator: u128) -> Self {
        // The remainder and denominator originate from u64 byte counts. Pack each in 64 bits.
        Self(self.0, (self.1 << 64) | denominator)
    }
}

impl Ord for Estimate {
    fn cmp(&self, other: &Self) -> Ordering {
        let mask = u128::from(u64::MAX);
        self.0.cmp(&other.0).then_with(|| {
            ((self.1 >> 64) * (other.1 & mask)).cmp(&((other.1 >> 64) * (self.1 & mask)))
        })
    }
}
impl PartialOrd for Estimate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Estimate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Estimate {}
