use anyhow::{Context, Result, ensure};

/// 交易所。领域内只表达证券在哪里上市或交易，不包含任何数据源编码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Market {
    Shanghai,
    Shenzhen,
    Beijing,
}

impl Market {
    /// 系统内部的规范市场代码；数据源格式由适配器转换。
    pub const fn code(self) -> &'static str {
        match self {
            Self::Shanghai => "XSHG",
            Self::Shenzhen => "XSHE",
            Self::Beijing => "BJ",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "XSHG" => Some(Self::Shanghai),
            "XSHE" => Some(Self::Shenzhen),
            "BJ" => Some(Self::Beijing),
            _ => None,
        }
    }
}

/// 证券类型；数值编码仅用于跨进程/存储边界，不参与领域判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum InstrumentType {
    Stock = 1,
    Index = 2,
}

impl TryFrom<u8> for InstrumentType {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::Stock),
            2 => Ok(Self::Index),
            _ => anyhow::bail!("unknown instrument type: {value}"),
        }
    }
}

/// 系统内唯一证券标识。code 不带市场后缀，例如 601899。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SecurityId {
    pub code: String,
    pub market: Market,
    pub instrument_type: InstrumentType,
}

impl SecurityId {
    pub fn new(code: impl Into<String>, market: Market, instrument_type: InstrumentType) -> Self {
        Self {
            code: code.into(),
            market,
            instrument_type,
        }
    }

    /// 规范完整代码，例如 601899.XSHG；仅用于配置和适配器边界。
    pub fn full_code(&self) -> String {
        format!("{}.{}", self.code, self.market.code())
    }

    /// 解析规范完整代码并指定证券类型。
    pub fn parse_with_type(text: &str, instrument_type: InstrumentType) -> Result<Self> {
        let (code, market) = text
            .split_once('.')
            .with_context(|| format!("invalid security code: {text}"))?;
        ensure!(
            code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit()),
            "invalid security code: {text}"
        );
        let market = Market::from_code(market)
            .with_context(|| format!("unknown market suffix in security code: {text}"))?;
        Ok(Self::new(code, market, instrument_type))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_codes_are_canonical_and_round_trip() {
        for (code, market) in [
            ("XSHG", Market::Shanghai),
            ("XSHE", Market::Shenzhen),
            ("BJ", Market::Beijing),
        ] {
            assert_eq!(market.code(), code);
            assert_eq!(Market::from_code(code), Some(market));
        }
        assert_eq!(Market::from_code("INDX"), None);
        assert_eq!(Market::from_code(""), None);
    }

    #[test]
    fn security_id_parses_and_formats_full_codes() {
        let security = SecurityId::parse_with_type("601899.XSHG", InstrumentType::Stock).unwrap();
        assert_eq!(security.code, "601899");
        assert_eq!(security.market, Market::Shanghai);
        assert_eq!(security.instrument_type, InstrumentType::Stock);
        assert_eq!(security.full_code(), "601899.XSHG");

        for invalid in ["601899", "60189.XSHG", "60189a.XSHG", "601899.INDX"] {
            assert!(SecurityId::parse_with_type(invalid, InstrumentType::Stock).is_err());
        }
    }

    #[test]
    fn instrument_type_rejects_unknown_codes() {
        assert_eq!(InstrumentType::try_from(1).unwrap(), InstrumentType::Stock);
        assert_eq!(InstrumentType::try_from(2).unwrap(), InstrumentType::Index);
        assert!(InstrumentType::try_from(0).is_err());
        assert!(InstrumentType::try_from(3).is_err());
    }
}
