// 共用同一历史股票池；SQL 中证券主表的别名固定为 sm，日期参数为 :date。
pub(super) const STOCK_UNIVERSE_FILTER: &str = r#"
sm.SecuCategory = 1 AND sm.SecuMarket IN (83, 90, 18)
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
