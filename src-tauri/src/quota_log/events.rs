//! Calculate increases against the last high, never the immediately preceding dip.
//! A recovery is an observation. We do not infer a refund or an award.
pub(crate) const REBOUND: f64 = 2.;
pub(crate) const RESET_SLOP: f64 = 120.;
#[derive(Debug, Copy, Clone, PartialEq)]
pub(crate) enum Change {
    Rise(f64),
    Hold,
    Recovery(f64),
    Moved(f64),
    Reset,
}
pub(crate) fn compare(high: f64, used: f64, old: Option<f64>, new: Option<f64>, ts: f64) -> Change {
    let restored = (high - used).max(0.);
    if let (Some(a), Some(b)) = (old, new) {
        if (a - b).abs() > RESET_SLOP {
            return if ts >= a && b > ts {
                Change::Reset
            } else {
                Change::Moved(restored)
            };
        }
    }
    if old.is_some_and(|t| ts > t + RESET_SLOP) {
        return Change::Reset;
    }
    if restored > REBOUND + 1e-8 {
        Change::Recovery(restored)
    } else if used > high + 1e-8 {
        Change::Rise(used - high)
    } else {
        Change::Hold
    }
}
pub(crate) fn label(change: Change, used: f64) -> Option<String> {
    match change {
        Change::Moved(d) if d > REBOUND && used <= 0.1 => {
            Some("额度恢复至接近满额，疑似提前重置".into())
        }
        Change::Moved(d) if d > REBOUND => {
            Some(format!("额度恢复 {d:.1} 个百分点，重置时间已调整"))
        }
        Change::Moved(_) => Some("重置时间已调整".into()),
        Change::Recovery(d) => Some(format!("额度恢复 {d:.1} 个百分点")),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_and_schedule_are_separate() {
        let f = |used, t, ts| compare(80., used, Some(500.), Some(t), ts);
        assert_eq!(f(78., 500., 200.), Change::Hold);
        assert_eq!(f(77.99, 500., 200.), Change::Recovery(80. - 77.99));
        assert_eq!(f(50., 900., 200.), Change::Moved(30.));
        assert_eq!(f(50., 900., 501.), Change::Reset);
        assert_eq!(f(81., 500., 210.), Change::Rise(1.));
    }
}
