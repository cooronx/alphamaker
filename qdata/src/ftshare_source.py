"""FTShare 格式只在此处出现，外部只接收内部记录。"""

import re
from bisect import bisect_right
from datetime import date, datetime, timedelta
from typing import Any
from zoneinfo import ZoneInfo

from .common import ROOT, day, days, integer, intervals, millis, number, security


# 证券目录只列现代码，行情接口在换码前后都会返回两个代码。
OLD_SYMBOL, NEW_SYMBOL = "300114.XSHE", "302132.XSHE"
CODE_SWITCH = date(2025, 2, 17)


# 各板块首批注册制新股的上市日。
IPO_START = {"star": date(2019, 7, 22), "chinext": date(2020, 8, 24), "main": date(2023, 4, 10)}


class FTShareRateLimit(RuntimeError):
    """上游限额使继续请求无效，终止本轮同步。"""


class FTShare:
    datasets = {"security", "calendar", "bars", "limits", "suspensions", "factors", "status", "market_cap"}

    def __init__(self):
        import ftshare
        from dotenv import load_dotenv
        from requests.adapters import HTTPAdapter
        from urllib3.util.retry import Retry
        load_dotenv(ROOT / ".env", override=False)
        self.client = ftshare.market_api(timeout=30)
        self._names = {}
        self._open_days = {}
        self.client.session.mount("https://", HTTPAdapter(max_retries=Retry(
            total=2, backoff_factor=1, backoff_max=10,
            status_forcelist=(500, 502, 503, 504), allowed_methods=("GET",),
            respect_retry_after_header=False)))
        self.client.session.hooks["response"].append(self.check_response)

    def check_response(self, response, *args, **options):
        if response.status_code == 429:
            wait = response.headers.get("Retry-After")
            response.close()
            hint = ("未配置 FTSHARE_API_KEY，当前为匿名访问；请在 FTShare 账号中心获取 Key 并配置。"
                    if not self.client.headers.get("FTSHARE_API_KEY") else "请核实 FTShare 账号额度。")
            raise FTShareRateLimit(f"FTShare HTTP 429 请求受限；服务端 Retry-After={wait} 秒。"
                                   f"{hint}本轮同步已停止，已入库批次保留。")

    def close(self):
        self.client.close()

    def rows(self, name, paged=False, **params):
        if paged:
            # 让 SDK 拉完分页再返回；调用者可按接口上限指定每页条数。
            params["all_pages"] = True
            params.setdefault("page_size", 200)
        result = getattr(self.client, name)(as_dataframe=False, **params)
        if not isinstance(result, list) or any(not isinstance(r, dict) for r in result):
            raise ValueError(f"{name} 返回结构变化，已停止写入")
        return result

    def securities(self, symbols, kind):
        rows = []
        if kind == "index":
            raw = self.rows("index_description_all", True)
            wanted = set(symbols)
            # 目录里的沪市代码和日线代码可能不同。只按六位代码和全名共同匹配。
            csi = {(r["symbol"].split(".")[0], r["full_name"]) for r in raw
                   if r["symbol"].endswith(".CSI") and r.get("full_name")}
            # 上游混有 h50009.SH 等其他代码体系，本期主键仅支持六位沪深代码。
            raw = [r for r in raw if re.fullmatch(r"[0-9]{6}\.(SH|SZ|XSHG|XSHE)", r["symbol"])]
            raw = [r for r in raw if not wanted or security(r["symbol"], kind)["symbol"] in wanted]
            if any(r["symbol"].endswith((".SH", ".XSHG")) for r in raw):
                csi.update((r["index_code"], r["index_name"])
                           for r in self.rows("index_description_list", True, page_size=100)
                           if r["index_orig"] == "中证指数" and r.get("index_name"))
        else:
            raw = []
            for symbol in symbols or [None]:
                raw.extend(self.rows("stock_description", True, symbol_id=symbol))
        companies_all = self.rows("company_list", True) if kind == "stock" and not symbols else None
        companies_by_code = {}
        for c in companies_all or []:
            companies_by_code.setdefault(c["stock_code"], []).append(c)
        for r in raw:
            if not r["symbol"].endswith((".SH", ".SZ", ".XSHG", ".XSHE")):
                continue
            if kind == "stock" and r["symbol"].startswith(("900", "200")):
                continue  # B股币种不同，不当作人民币A股入库。
            item = security(r["symbol"], kind, "ftshare")
            if kind == "index" and item["market"] == "XSHG" and (item["code"], r.get("full_name")) in csi:
                item["source_codes"]["ftshare"]["symbol"] = item["code"] + ".CSI"
            board = r.get("board")
            boards = {"xshg-main": "main", "xshe-main": "main", "xshg-star": "star", "xshe-chi-next": "chinext"}
            if board is not None and board not in boards:
                raise ValueError(f"未知上市板块：{board}")
            item.update(name=r.get("name"), board=boards.get(board) if board is not None else None,
                        listed_date=day(r.get("listing_date")), delisted_date=day(r.get("delisting_date")))
            if kind == "stock":
                companies = companies_by_code.get(item["code"], []) if companies_all is not None else self.rows(
                    "company_list", True, stock_code=item["code"])
                codes = {c["company_code"] for c in companies if c["stock_code"] == item["code"]}
                if len(codes) > 1:
                    raise ValueError(f"公司映射不唯一：{item['symbol']}")
                if codes:
                    item["source_codes"]["ftshare"]["company_code"] = codes.pop()
            rows.append(item)
        returned = {r["symbol"] for r in rows}
        if kind == "stock" and OLD_SYMBOL not in returned and (
                OLD_SYMBOL in symbols or (not symbols and NEW_SYMBOL in returned)):
            old = security("300114.SZ", source="ftshare")
            old.update(listed_date=date(2010, 8, 27), board="chinext")
            rows.append(old)
            returned.add(OLD_SYMBOL)
        if symbols and set(symbols) != returned:
            raise ValueError("部分证券未返回基础信息，已停止整批同步")
        return rows

    def calendar(self, start: date, end: date) -> list[dict[str, Any]]:
        payload = self.client.trading_calendar(market="cn", start_date=int(start.strftime("%Y%m%d")),
                                              end_date=int(end.strftime("%Y%m%d")), raw=True)
        data = payload["data"]
        if day(data["start_date"]) != start or day(data["end_date"]) != end or data["market"] != "cn":
            raise ValueError("交易日历返回范围与请求不一致")
        trading = {day(d) for d in data["trade_dates"]}
        if any(d is None or d < start or d > end for d in trading):
            raise ValueError("交易日历含无效日期")
        self._open_days.update((d, d in trading) for d in days(start, end))
        return [dict(market=m, calendar_date=d, is_open=d in trading, source="ftshare")
                for m in ("XSHG", "XSHE") for d in days(start, end)]

    def ipo_no_limit(self, item, d):
        listed = item.get("listed_date")
        first = IPO_START.get(item.get("board"))
        if not d or not listed or not first or not first <= listed <= d:
            return False
        # 全量下载复用交易日历；增量同步可能从上市第二天开始，向前补查。
        count = 0
        current = d
        while current >= listed:
            if current not in self._open_days:
                self.calendar(max(listed, current - timedelta(days=30)), current)
            if self._open_days[current]:
                count += 1
                if count > 5:
                    return False
            elif current in (listed, d):
                return False
            current -= timedelta(days=1)
        return True

    def name_ranges(self, item):
        """使用历史简称的原始生效区间，不能用本次同步起点推断首日。"""
        sid = item["security_id"]
        if sid not in self._names:
            symbol = item["code"] + (".SH" if item["market"] == "XSHG" else ".SZ")
            ranges = []
            for r in self.rows("namechange", trade_code=symbol):
                if security(r["trade_code"])["security_id"] != sid:
                    raise ValueError("曾用名接口返回错误证券")
                left, right = day(r.get("start_date")), day(r.get("end_date"))
                if left:
                    name = r["name"].strip()
                    retiring = name.startswith("退市") or name.endswith("退")
                    ranges.append((left, right + timedelta(days=1) if right else date.max, name, retiring))
            ranges.sort()
            if any(a[1] > b[0] for a, b in zip(ranges, ranges[1:])):
                raise ValueError("曾用名区间重叠")
            self._names[sid] = ranges
        return self._names[sid]

    def delisting_first_day(self, item, d):
        start = None
        for left, right, _, retiring in reversed(self.name_ranges(item)):
            if left > d:
                continue
            if not retiring or (right <= d and right != start):
                break
            start = left
        if start is None:
            return False
        # 增量下载可能从整理期中间开始，回看至上一交易日即可。
        current = d
        while current >= start:
            if current not in self._open_days:
                self.calendar(max(start, current - timedelta(days=30)), current)
            if self._open_days[current] != (current == d):
                return False
            current -= timedelta(days=1)
        return True

    def limit_row(self, item, raw):
        d = day(raw["trade_date"])
        row = dict(security_id=item["security_id"], trade_date=d, price_limit_source="ftshare")
        pre_close = number(raw.get("pre_close"))
        if pre_close is not None and pre_close > 0:
            row["pre_close"] = pre_close
        up, down = number(raw.get("up_limit")), number(raw.get("down_limit"))
        both_null = raw.get("up_limit", False) is None and raw.get("down_limit", False) is None
        if self.delisting_first_day(item, d):
            if both_null:
                return dict(row, has_price_limit=False, limit_up=None, limit_down=None)
            # 旧规过渡股首日仍有限价。只在开盘价已越界时纠正残留的 ST 限价。
            if up is not None and down is not None and up >= down > 0:
                bars, _ = self.fetch("bars", [item["symbol"]], "stock", d, d, metadata=[item], allow_empty=True)
                if len(bars) == 1 and bars[0]["volume"] and not down <= bars[0]["open"] <= up:
                    return dict(row, has_price_limit=False, limit_up=None, limit_down=None)
        if up is not None and down is not None:
            return dict(row, has_price_limit=True, limit_up=up, limit_down=down)
        # 只接受接口明确返回的双 null，不能把单边缺价或异常占位符当作无限价。
        if both_null and self.ipo_no_limit(item, d):
            return dict(row, has_price_limit=False, limit_up=None, limit_down=None)
        # 参考价可独立有效，不推断涨跌停状态。
        if "pre_close" in row:
            return dict(row, has_price_limit=None, limit_up=None, limit_down=None)
        return None

    def fetch(self, dataset, symbols, kind, start, end, **options):
        if dataset not in self.datasets:
            raise ValueError(f"FTShare 不支持 {dataset}")
        if dataset == "suspensions":
            return self.fetch_suspensions(symbols, kind, start, end)
        if dataset == "calendar":
            return self.calendar(start, end), []
        metadata = options.get("metadata") or self.securities(symbols, kind)
        if dataset == "security":
            return metadata, []
        if not symbols:
            raise ValueError("该数据集需要指定证券")
        if kind == "index" and dataset != "bars":
            raise ValueError(f"{dataset} 仅支持股票")
        if dataset == "status":
            return self.status(metadata, start, end), metadata
        result = []
        for item in metadata:
            symbol, sid = item["symbol"], item["security_id"]
            if dataset == "factors":
                raw = self.rows("stock_adjust_factor", True, symbol=symbol,
                                start_date=start.strftime("%Y%m%d"), end_date=end.strftime("%Y%m%d"), page_size=2000)
                converted = self.factor_rows(raw, start, end)
                if not converted:
                    raise ValueError(f"{symbol} 在请求区间没有有效累计因子，不能默认填1")
                if any(r["security_id"] != sid for r in converted):
                    raise ValueError("复权因子返回错误证券")
                result.extend(converted)
            elif dataset == "bars":
                method = "stock_candlesticks" if kind == "stock" else "index_candlesticks"
                if kind == "index":
                    symbol = item["source_codes"]["ftshare"]["symbol"]
                # 单次最多12个自然月，按年切分，避免把多年行情拆成逐月重复请求。
                for year in range(start.year, end.year + 1):
                    left, right = max(start, date(year, 1, 1)), min(end, date(year, 12, 31))
                    if item.get("listed_date"):
                        left = max(left, item["listed_date"])
                    if item.get("delisted_date"):
                        right = min(right, item["delisted_date"] - timedelta(days=1))
                    if left > right:
                        continue
                    raw = self.rows(method, symbol=symbol, interval_unit="day", adjust_kind="none",
                                    since_ts_millis=millis(left), until_ts_millis=millis(right + timedelta(days=1)) - 1)
                    # 逐段检查，避免早年为空、近年有数据时把多年区间误报为成功。
                    # 纯休市区间可以合法为空；上市前和退市后的已知区间已在上面裁掉。
                    if not raw and not options.get("allow_empty") and (options.get("trading_days") or any(r["is_open"] for r in self.calendar(left, right))):
                        raise ValueError(f"{symbol} {left} 至 {right} 日线为空，不能确认历史覆盖")
                    for r in raw:
                        row = self.bar_row(r, item)
                        if not left <= row["trade_date"] <= right:
                            raise ValueError("K线日期超出请求范围")
                        result.append(row)
            elif dataset == "limits":
                for r in self.rows("stk_limit", True, symbol=symbol, start_date=start.strftime("%Y%m%d"),
                                   end_date=end.strftime("%Y%m%d"), instrument_type="stock"):
                    if security(r.get("symbol") or r["ts_code"])["security_id"] != sid:
                        raise ValueError("限价接口返回错误证券")
                    if row := self.limit_row(item, r):
                        result.append(row)
            elif dataset == "market_cap":
                for r in self.rows("eastmoney_stock_valuation", True, symbol=item["code"],
                                   start_date=start.strftime("%Y%m%d"), end_date=end.strftime("%Y%m%d")):
                    if r["stock_code"] != item["code"]:
                        raise ValueError("市值接口返回错误证券")
                    value = number(r.get("total_market_cap"))
                    if value is not None:
                        result.append(dict(security_id=sid, trade_date=day(r["trade_date"]),
                                           total_market_cap=value, source="ftshare"))
        return result, metadata

    def bar_row(self, raw, item):
        # 来源时间戳是毫秒；统一按中国交易日期落库，不使用机器本地时区。
        return dict(security_id=item["security_id"],
                    trade_date=datetime.fromtimestamp(int(raw["ts_millis"]) / 1000, ZoneInfo("Asia/Shanghai")).date(),
                    **{k: number(raw[k]) for k in ("open", "high", "low", "close")},
                    volume=integer(raw.get("volume")), amount=number(raw.get("turnover")), source="ftshare")

    def factor_rows(self, raw, start, end):
        """保留供应商的绝对累计尺度；首条为观测基准，后续只保存变化日。"""
        unique = {}
        for r in raw:
            item = security(r["symbol"])
            # ex_adj_factor 才是累计值；不逐日乘 adj_factor，也不按查询窗口归一为1。
            dt, value = day(r["trade_date"]), number(r.get("ex_adj_factor"))
            if dt is None or not start <= dt <= end or value is None or value <= 0:
                raise ValueError("复权因子日期或累计值无效；不能用当日因子或1代替")
            key = item["security_id"], dt
            if key in unique and unique[key] != value:
                raise ValueError("同日累计因子冲突")
            unique[key] = value
        result, previous = [], {}
        for (sid, dt), value in sorted(unique.items()):
            if previous.get(sid) != value:
                result.append(dict(security_id=sid, ex_date=dt, cumulative_factor=value, source="ftshare"))
            previous[sid] = value
        return result

    def fetch_suspensions(self, symbols, kind, start, end):
        metadata = self.securities(symbols, kind)
        if kind != "stock":
            raise ValueError("停牌仅支持股票")
        result = []
        for d in sorted(r["calendar_date"] for r in self.calendar(start, end)
                        if r["market"] == "XSHG" and r["is_open"]):
            raw = self.rows("suspension_list", True, trade_date=d.strftime("%Y%m%d"))
            active = [item for item in metadata if item.get("listed_date") and d >= item["listed_date"]
                      and (not item.get("delisted_date") or d < item["delisted_date"])]
            result.extend(self.suspension_rows(raw, active, d))
        return result, metadata

    def suspension_rows(self, raw, metadata, d):
        """共用全天停牌口径；只有完整请求成功后的空名单才表示无停牌。"""
        full_day = set()
        for r in raw:
            if r["suspension_type"] not in ("pre-market", "intra-day", "full-day"):
                raise ValueError("未知停牌类型")
            if r["suspension_type"] == "full-day":
                if r["symbol"].endswith((".BJ", ".BJSE")):
                    continue
                full_day.add(security(r["symbol"])["security_id"])
        return [dict(security_id=item["security_id"], trade_date=d,
                     is_suspended=item["security_id"] in full_day, suspension_source="ftshare") for item in metadata]

    def status(self, metadata, start, end, trading=None):
        risk_by_day = {}
        if trading is None:
            trading = sorted(r["calendar_date"] for r in self.calendar(start, end)
                             if r["market"] == "XSHG" and r["is_open"])
        for d in trading:
            risks = self.rows("risk_warning_stocks", True, date=d.strftime("%Y%m%d"))
            if not risks:
                raise ValueError(f"{d} 风险名单为空，无法区分无风险股与历史覆盖缺失")
            risk_by_day[d] = {}
            for risk in risks:
                code = risk["stock_code"]
                if not isinstance(code, str) or len(code) != 6 or not code.isascii() or not code.isdigit():
                    raise ValueError("风险名单的股票代码格式变化")
                if code in risk_by_day[d] and risk_by_day[d][code] != risk:
                    raise ValueError("风险名单含冲突的证券记录")
                risk_by_day[d][code] = risk
        result = []
        for item in metadata:
            name_ranges = self.name_ranges(item)
            # 换码不等于公司退市，旧代码的风险状态只跟踪到换码前。
            until = CODE_SWITCH if item["symbol"] == OLD_SYMBOL else item.get("delisted_date")
            boundaries = sorted({start, end + timedelta(days=1)} | set(trading)
                                | {d for a, b, _, _ in name_ranges for d in (a, b) if start <= d <= end}
                                | {d for d in (item.get("listed_date"), until) if d and start <= d <= end})
            raw = []
            for left, right in zip(boundaries, boundaries[1:]):
                name, retiring = next(((n, flag) for a, b, n, flag in name_ranges if a <= left < b),
                                      (None, False))
                prior = bisect_right(trading, left) - 1
                state = None
                active = item.get("listed_date") and left >= item["listed_date"] and (not until or left < until)
                if prior >= 0 and active:
                    risk = risk_by_day[trading[prior]].get(item["code"])
                    if risk:
                        state = {"ST": "st", "*ST": "star_st"}.get(risk["risk_type"])
                        if state is None:
                            raise ValueError(f"未知风险类型：{risk['risk_type']}")
                    else:
                        state = "normal"  # 成功拉完整当日名单且在上市区间，才认定正常。
                if state is not None or name:
                    raw.append(dict(security_id=item["security_id"], effective_date=left, valid_to=right,
                                    risk_status=state, name=name, source="ftshare",
                                    is_delisting=retiring and (not until or left < until)))
            result.extend(intervals(raw, ("risk_status", "name", "is_delisting")))
        return result

    def daily(self, dataset, metadata, d):
        """全市场单日批量接口；不逐股重复请求整段历史。"""
        by_code = {r["code"]: r for r in metadata}
        result = []
        if dataset in ("bars", "factors"):
            name = "stock_candlesticks_daily" if dataset == "bars" else "stock_adjust_factor"
            field = "trade_code" if dataset == "bars" else "symbol"
            raw = self.rows(name, True, trade_date=d.strftime("%Y%m%d"),
                            page_size=500 if dataset == "bars" else 2000)
            selected = []
            for r in raw:
                code = r[field]
                if code.endswith((".BJ", ".BJSE")) or code.startswith(("900", "200")):
                    continue
                item = by_code.get(code.split(".")[0])
                if not item or security(code)["security_id"] != item["security_id"]:
                    continue
                if dataset == "bars":
                    row = self.bar_row(r, item)
                    if row["trade_date"] != d:
                        raise ValueError("日K快照返回错误日期")
                    result.append(row)
                else:
                    selected.append(r)
            if dataset == "factors":
                result = self.factor_rows(selected, d, d)
        elif dataset == "suspensions":
            # 空停牌名单可合法；只更新已取得日线的证券，不能制造停牌日价格。
            raw = self.rows("suspension_list", True, trade_date=d.strftime("%Y%m%d"))
            return self.suspension_rows(raw, metadata, d)
        elif dataset == "limits":
            raw = self.rows("stk_limit", True, instrument_type="stock", trade_date=d.strftime("%Y%m%d"), page_size=500)
            for r in raw:
                full_code = r.get("symbol") or r["ts_code"]
                if full_code.endswith((".BJ", ".BJSE")) or full_code.startswith(("900", "200")):
                    continue
                sid = security(full_code)["security_id"]
                item = by_code.get(full_code.split(".")[0])
                if not item or item["security_id"] != sid:
                    continue
                if row := self.limit_row(item, r):
                    result.append(row)
        elif dataset == "market_cap":
            raw = self.rows("eastmoney_stock_valuation", True, trade_date=d.strftime("%Y%m%d"))
            for r in raw:
                item = by_code.get(r["stock_code"])
                value = number(r.get("total_market_cap"))
                if item and value is not None:
                    result.append(dict(security_id=item["security_id"], trade_date=day(r["trade_date"]),
                                       total_market_cap=value, source="ftshare"))
        else:
            raise ValueError(f"不支持的全市场日数据：{dataset}")
        if not raw or (dataset in ("bars", "factors") and not result):
            raise ValueError(f"{dataset} 在交易日 {d} 没有返回数据，不能确认历史覆盖")
        return result
