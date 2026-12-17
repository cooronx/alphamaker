// 科创板已上市存托凭证在聚源属于 41，排除未上市的占位代码。
pub(super) const STOCK_CATEGORY: &str = r#"(sm.SecuCategory = 1 OR
    (sm.SecuCategory = 41 AND sm.SecuMarket = 83 AND sm.ListedSector = 7
     AND sm.ListedDate IS NOT NULL))"#;

// 共用同一历史股票池；SQL 中证券主表的别名固定为 sm，日期参数为 :date。
pub(super) const STOCK_UNIVERSE_FILTER: &str = r#"
{stock_category} AND sm.SecuMarket IN (83, 90, 18)
  AND sm.ListedSector IN (1, 6, 7, 8)
  AND sm.ListedDate < DATE_ADD(:date, INTERVAL 1 DAY)
  AND (CASE WHEN sm.ListedSector = 7 THEN (
      SELECT ls.ChangeType FROM lc_stibliststatus ls
      WHERE ls.InnerCode = sm.InnerCode AND ls.ChangeDate < DATE_ADD(:date, INTERVAL 1 DAY)
        AND ls.ChangeType IN (1, 2, 3, 4, 5, 6)
      ORDER BY ls.ChangeDate DESC, ls.ID DESC LIMIT 1
  ) ELSE (
      SELECT ls.ChangeType FROM lc_liststatus ls
      WHERE ls.InnerCode = sm.InnerCode AND ls.SecuMarket = sm.SecuMarket
        AND ls.ChangeDate < DATE_ADD(:date, INTERVAL 1 DAY)
        AND ls.ChangeType IN (1, 2, 3, 4, 5, 6)
      ORDER BY ls.ChangeDate DESC, ls.ID DESC LIMIT 1
  ) END) IN (1, 3, 6)
"#;

// CodeDefine=1 为正式交易代码。先缩小到股票代码表，避免按未建索引的 InnerCode 反复扫表。
pub(super) const CODE_PERIODS: &str = r#"
LEFT JOIN (
    SELECT DISTINCT InnerCode, SecuCode, BeginDate, StopDate
    FROM lc_codechange
    WHERE CodeDefine = 1 AND SecuMarket IN (83, 90, 18)
) c ON c.InnerCode = sm.InnerCode
"#;
