use chrono::NaiveDate;

/// 有序、无重复的交易日历。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradingCalendar(Vec<NaiveDate>);

impl TradingCalendar {
    pub fn new(days: Vec<NaiveDate>) -> anyhow::Result<Self> {
        anyhow::ensure!(!days.is_empty(), "empty trading calendar");
        anyhow::ensure!(
            days.windows(2).all(|window| window[0] < window[1]),
            "trading calendar must be sorted and unique"
        );
        Ok(Self(days))
    }

    pub fn as_slice(&self) -> &[NaiveDate] {
        &self.0
    }
}
