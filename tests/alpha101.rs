use polars::prelude::*;
use prismalpha::factors;
use prismalpha::factors::alpha101::{alpha001, alpha003, alpha006};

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

#[test]
fn alpha006_is_negative_of_each_security_correlation() -> PolarsResult<()> {
    let mut dates = Vec::new();
    let mut symbols = Vec::new();
    let mut opens = Vec::new();
    let mut volumes = Vec::new();
    for day in 0..10 {
        dates.extend([day, day]);
        symbols.extend(["000001", "000002"]);
        opens.extend([day as f64 + 1.0, 10.0 - day as f64]);
        volumes.extend([day as f64 + 1.0, day as f64 + 1.0]);
    }
    let input = df!(
        "date" => dates, "symbol_id" => symbols, "market" => ["SH"; 20],
        "instrument_type" => [1u32; 20], "open" => opens, "volume" => volumes
    )?
    .lazy()
    .with_column(col("date").cast(DataType::Date));
    let output = alpha006(input)?.collect()?;
    let last = output
        .clone()
        .lazy()
        .filter(col("date").cast(DataType::Int32).eq(lit(9)))
        .sort(["symbol_id"], Default::default())
        .collect()?;
    let values = last.column("alpha006")?.f64()?;
    assert!((values.get(0).unwrap() + 1.0).abs() < 1e-12);
    assert!((values.get(1).unwrap() - 1.0).abs() < 1e-12);
    let warmup = output
        .lazy()
        .filter(col("date").cast(DataType::Int32).lt(lit(9)))
        .collect()?;
    assert_eq!(warmup.column("alpha006")?.null_count(), warmup.height());
    Ok(())
}

#[test]
fn registered_alpha101_factors_run_on_standard_panel() -> PolarsResult<()> {
    const DAYS: usize = 260;
    let securities = [
        ("000001", "SH", 1),
        ("000002", "SH", 1),
        ("000003", "SZ", 1),
        ("000004", "SZ", 2),
        ("000005", "BJ", 1),
    ];
    let mut dates = Vec::new();
    let mut symbols = Vec::new();
    let mut markets = Vec::new();
    let mut kinds = Vec::new();
    let mut opens = Vec::new();
    let mut highs = Vec::new();
    let mut lows = Vec::new();
    let mut closes = Vec::new();
    let mut volumes = Vec::new();
    let mut amounts = Vec::new();
    let mut vwaps = Vec::new();
    let mut returns = Vec::new();
    // 逆序输入，覆盖 prepare 的排序；数据保持非恒定，避免所有因子都因常数截面为空。
    for day in (0..DAYS).rev() {
        for (i, &(symbol, market, kind)) in securities.iter().enumerate() {
            let base = 10.0 + ((i * 3 + day * 5) % 11) as f64 * 0.5 + day as f64 * 0.01;
            let volume = 1_000.0
                + day as f64 * 3.0
                + i as f64 * 17.0
                + ((day * 5 + i * 7) % 13) as f64 * 20.0;
            let close = base + 0.2 + ((day * 3 + i * 5) % 11) as f64 * 0.05;
            dates.push(day as i32);
            symbols.push(symbol);
            markets.push(market);
            kinds.push(kind);
            opens.push(base);
            highs.push(base + 0.5);
            lows.push(base - 0.5);
            closes.push(close);
            volumes.push(volume);
            amounts.push(close * volume);
            vwaps.push((base + 0.5 + base - 0.5 + close) / 3.0);
            returns.push(((day + i) % 7) as f64 / 1_000.0 - 0.002);
        }
    }
    let input = df!(
        "date" => dates,
        "symbol_id" => symbols,
        "market" => markets,
        "instrument_type" => kinds,
        "open" => opens,
        "high" => highs,
        "low" => lows,
        "close" => closes,
        "volume" => volumes,
        "amount" => amounts,
        "vwap" => vwaps,
        "returns" => returns,
    )?
    .lazy()
    .with_column(col("date").cast(DataType::Date));

    for &name in factors::names() {
        let spec = factors::lookup(name).unwrap();
        let output = (spec.compute)(input.clone())?.collect()?;
        assert_eq!(output.height(), DAYS * securities.len(), "{name}");
        assert_eq!(output.width(), 5, "{name}");
        assert_eq!(
            output
                .get_column_names()
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            ["date", "symbol_id", "market", "instrument_type", name],
        );
        assert!(
            output
                .column(name)?
                .f64()?
                .iter()
                .flatten()
                .any(f64::is_finite),
            "{name} produced no finite values"
        );
    }
    Ok(())
}
