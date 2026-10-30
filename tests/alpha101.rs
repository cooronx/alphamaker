use polars::prelude::*;
use prismalpha::factors::alpha101::{alpha001, alpha003};

#[test]
fn alpha001_matches_hand_calculated_windows_and_cross_section() -> PolarsResult<()> {
    let mut dates = Vec::new();
    let mut markets = Vec::new();
    let mut kinds = Vec::new();
    let mut closes = Vec::new();
    let mut returns = Vec::new();
    // 逆序、交错输入；同代码的不同市场/证券类型必须分别计算时序。
    for day in (0..25).rev() {
        for (market, kind) in [("SH", 1), ("SZ", 1), ("SH", 2), ("BJ", 1)] {
            dates.push(day);
            markets.push(market);
            kinds.push(kind);
            closes.push(if kind == 2 && day == 22 {
                100.0
            } else {
                day as f64 + 1.0
            });
            returns.push(match (market, kind) {
                ("SH", 1) => 0.01,
                ("SH", 2) => 0.0,
                ("BJ", _) if day == 23 => -0.5,
                ("BJ", _) if day == 24 => -0.035,
                _ => -0.01,
            });
        }
    }
    let input = df!(
        "date" => dates, "symbol_id" => ["000001"; 100],
        "market" => markets, "instrument_type" => kinds,
        "close" => closes, "returns" => returns
    )?
    .lazy()
    .with_column(col("date").cast(DataType::Date))
    .collect()?;
    let output = alpha001(input.clone().lazy())?.collect()?;
    assert_eq!(output.height(), 100);
    assert_eq!(
        output
            .get_column_names()
            .iter()
            .map(|name| name.as_str())
            .collect::<Vec<_>>(),
        ["date", "symbol_id", "market", "instrument_type", "alpha001"]
    );
    let day = |n| col("date").cast(DataType::Int32).eq(lit(n));
    let last = output
        .clone()
        .lazy()
        .filter(day(24))
        .sort(["market", "instrument_type"], Default::default())
        .collect()?;
    // 最后五日：SH/1 价格递增，argmax=5；SZ 波动率全零，argmax=1；
    // SH/2 价格峰值在第3位；BJ 波动率第4位达到峰值，第5位下降，取4。
    // 按 BJ、SH/1、SH/2、SZ 排序，截面秩为 3、4、2、1，再除以4并减0.5。
    let actual = last.column("alpha001")?.f64()?;
    for (row, expected) in [0.25, 0.5, 0.0, -0.25].into_iter().enumerate() {
        assert!(
            (actual.get(row).unwrap() - expected).abs() < 1e-10,
            "row {row}, expected {expected}: {last:?}"
        );
    }
    for (market, first_valid_day) in [("SH", 4), ("SZ", 23), ("BJ", 23)] {
        let warmup = output
            .clone()
            .lazy()
            .filter(
                col("market")
                    .eq(lit(market))
                    .and(col("date").cast(DataType::Int32).lt(lit(first_valid_day))),
            )
            .collect()?;
        assert_eq!(warmup.column("alpha001")?.null_count(), warmup.height());
    }
    // 缺失/非法收益不能落入 close 分支，更不能参与当日截面排名。
    for invalid in [None, Some(f64::NAN), Some(f64::INFINITY)] {
        let input = input.clone().lazy().with_column(
            when(
                day(24)
                    .and(col("market").eq(lit("SH")))
                    .and(col("instrument_type").eq(lit(1))),
            )
            .then(invalid.map(lit).unwrap_or_else(|| lit(NULL)))
            .otherwise(col("returns"))
            .alias("returns"),
        );
        let last = alpha001(input)?
            .filter(day(24))
            .sort(["market", "instrument_type"], Default::default())
            .collect()?;
        let values = last.column("alpha001")?.f64()?;
        assert_eq!(values.get(1), None);
        for (row, expected) in [(0, 0.5), (2, 1.0 / 6.0), (3, -1.0 / 6.0)] {
            assert!((values.get(row).unwrap() - expected).abs() < 1e-10);
        }
    }
    // 截去未来一天，历史输出必须相同。
    let prefix = alpha001(
        input
            .lazy()
            .filter(col("date").cast(DataType::Int32).lt(lit(24))),
    )?
    .collect()?;
    let expected = output
        .lazy()
        .filter(col("date").cast(DataType::Int32).lt(lit(24)))
        .collect()?;
    assert!(prefix.equals_missing(&expected));
    Ok(())
}

#[test]
fn alpha003_ranks_cross_sections_before_correlating_each_security() -> PolarsResult<()> {
    let mut dates = Vec::new();
    let mut markets = Vec::new();
    let mut kinds = Vec::new();
    let mut opens = Vec::new();
    let mut volumes = Vec::new();
    for day in (0..11).rev() {
        for (i, (market, kind)) in [("SH", 1), ("SZ", 1), ("SH", 2), ("BJ", 1)]
            .into_iter()
            .enumerate()
        {
            dates.push(day);
            markets.push(market);
            kinds.push(kind);
            // 改变原值的尺度，确保计算的是截面排名的相关，而不是原始量价相关。
            opens.push(
                if day % 2 == 0 {
                    [10., 20., 30., 40.]
                } else {
                    [200., 300., 100., 400.]
                }[i],
            );
            volumes.push(
                if day % 2 == 0 {
                    [100., 200., 300., 400.]
                } else {
                    [30., 10., 20., 40.]
                }[i],
            );
        }
    }
    let input = df!(
        "date" => dates, "symbol_id" => ["000001"; 44], "market" => markets,
        "instrument_type" => kinds, "open" => opens, "volume" => volumes
    )?
    .lazy()
    .with_column(col("date").cast(DataType::Date))
    .collect()?;
    let output = alpha003(input.clone().lazy())?.collect()?;
    assert_eq!(output.height(), 44);
    assert_eq!(output.width(), 5);
    let day = col("date").cast(DataType::Int32);
    let warmup = output
        .clone()
        .lazy()
        .filter(day.clone().lt(lit(9)))
        .collect()?;
    assert_eq!(warmup.column("alpha003")?.null_count(), 36);
    let last = output
        .clone()
        .lazy()
        .filter(day.clone().eq(lit(10)))
        .sort(["market", "instrument_type"], Default::default())
        .collect()?;
    // BJ 排名恒定；SH/1 和 SH/2 的排名同向变化；SZ 的排名反向变化。
    assert_eq!(last.column("alpha003")?.f64()?.get(0), None);
    for (row, expected) in [(1, -1.0), (2, -1.0), (3, 1.0)] {
        assert!((last.column("alpha003")?.f64()?.get(row).unwrap() - expected).abs() < 1e-10);
    }
    for field in ["open", "volume"] {
        for invalid in [None, Some(f64::NAN), Some(f64::INFINITY)] {
            let changed = input.clone().lazy().with_column(
                when(
                    day.clone()
                        .eq(lit(0))
                        .and(col("market").eq(lit("SH")))
                        .and(col("instrument_type").eq(lit(1))),
                )
                .then(invalid.map(lit).unwrap_or_else(|| lit(NULL)))
                .otherwise(col(field))
                .alias(field),
            );
            let result = alpha003(changed)?
                .filter(
                    col("market")
                        .eq(lit("SH"))
                        .and(col("instrument_type").eq(lit(1))),
                )
                .collect()?;
            assert_eq!(result.column("alpha003")?.f64()?.get(9), None);
            assert!((result.column("alpha003")?.f64()?.get(10).unwrap() + 1.0).abs() < 1e-10);
        }
    }
    let prefix = alpha003(input.lazy().filter(day.clone().lt(lit(10))))?.collect()?;
    assert!(prefix.equals_missing(&output.lazy().filter(day.lt(lit(10))).collect()?));
    Ok(())
}
