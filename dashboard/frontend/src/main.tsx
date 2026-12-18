import { useEffect, useState } from "react"
import { createRoot } from "react-dom/client"
import {
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  CalendarDays,
  ChevronDown,
  Database,
  Layers3,
  ListOrdered,
  RefreshCw,
  Search,
} from "lucide-react"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Charts, fmt, type Detail } from "./charts"
import "./style.css"

type Factor = {
  factor: string
  horizon: number
  ic: number | null
  icir: number | null
  positive: number | null
  days: number
}
type Run = { id: string; factors: Factor[] }

function useApi<T>(url: string, version: number): { value?: T; error?: string } {
  const [result, setResult] = useState<{ url: string; version: number; value?: T; error?: string }>()
  useEffect(() => {
    const controller = new AbortController()
    fetch(url, { signal: controller.signal })
      .then(async (r) => {
        if (!r.ok) throw new Error((await r.json()).detail || "无法读取回测")
        return r.json()
      })
      .then((value) => setResult({ url, version, value }))
      .catch((e) => {
        if (!controller.signal.aborted) setResult({ url, version, error: e.message })
      })
    return () => controller.abort()
  }, [url, version])
  return result?.url === url && result.version === version ? result : {}
}

function label(id: string) {
  return id
    .replace(/_(\d{8})_(\d{8})/, "")
    .replace(/^alpha101(?=_|$)/, "Alpha101")
    .replace("_industry_l2_neutral", " · 二级行业中性化")
    .replace("_industry_l1_neutral", " · 一级行业中性化")
    .replace("_joint_neutral", " · 联合中性化")
    .replace("_raw_check", " · 原始校验")
}

function dateRange(id: string) {
  return id
    .match(/\d{8}/g)
    ?.map((s) => s.slice(0, 4) + "." + s.slice(4, 6) + "." + s.slice(6))
    .join(" – ")
}

function Ranking({
  rows,
  active,
  select,
}: {
  rows: Factor[]
  active: string
  select: (s: string) => void
}) {
  const [query, setQuery] = useState("")
  const [sort, setSort] = useState<"factor" | "ic" | "icir">("icir")
  const [asc, setAsc] = useState(false)
  const ranked = [...rows].sort((a, b) => {
    const x = a[sort],
      y = b[sort]
    if (x == null || y == null) return Number(x == null) - Number(y == null)
    return (x > y ? 1 : x < y ? -1 : 0) * (asc ? 1 : -1)
  })
  const list = ranked
    .map((r, i) => ({ ...r, rank: i + 1 }))
    .filter((r) => r.factor.toLowerCase().includes(query.trim().toLowerCase()))
  return (
    <aside className="card ranking">
      <h2>
        <ListOrdered />
        因子排行 <span className="count">{rows.length}</span>
      </h2>
      <div className="search">
        <Search />
        <Input
          type="search"
          aria-label="搜索因子"
          placeholder="搜索因子组或名称"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </div>
      <div className="columns">
        {(["factor", "ic", "icir"] as const).map((key, i) => {
          const Icon = sort !== key ? ArrowUpDown : asc ? ArrowUp : ArrowDown
          return (
            <button
              key={key}
              className={sort === key ? "sorted" : ""}
              onClick={() => {
                setSort(key)
                setAsc(sort === key ? !asc : key === "factor")
              }}
            >
              {["因子", "Rank IC", "ICIR"][i]}
              <Icon size={13} />
            </button>
          )
        })}
      </div>
      <div className="list" key={sort + asc + query}>
        {list.map((r) => (
          <button
            className="entry"
            key={r.factor}
            aria-pressed={active === r.factor}
            onClick={() => select(r.factor)}
          >
            <span className="flex items-center" title={r.factor}>
              <small className="shrink-0">{r.rank}</small>
              <span className="truncate">
                {r.factor.slice(r.factor.indexOf(".") + 1)}
                {r.factor.includes(".") && (
                  <span className="block truncate text-xs font-normal text-slate-500">
                    {r.factor.split(".")[0]}
                  </span>
                )}
              </span>
            </span>
            <span className={(r.ic ?? 0) < 0 ? "negative" : "positive"}>{fmt(r.ic, true)}</span>
            <span>{fmt(r.icir)}</span>
          </button>
        ))}
        {!list.length && <p className="notice">没有匹配的因子</p>}
      </div>
    </aside>
  )
}

function Research({ run, version }: { run: Run; version: number }) {
  const horizons = [...new Set(run.factors.map((r) => r.horizon))].sort((a, b) => a - b)
  const [period, setPeriod] = useState(5)
  const horizon = horizons.includes(period) ? period : horizons[0]
  const rows = run.factors.filter((r) => r.horizon === horizon)
  const [factor, setFactor] = useState("")
  const row =
    rows.find((r) => r.factor === factor) ??
    rows.reduce((best, r) => ((r.icir ?? -Infinity) > (best.icir ?? -Infinity) ? r : best))
  const params = new URLSearchParams({ run: run.id, factor: row.factor, horizon: String(horizon) })
  const detail = useApi<Detail>("/api/detail?" + params, version)
  return (
    <div className="workspace">
      <Ranking key={run.id} rows={rows} active={row.factor} select={setFactor} />
      <main>
        <section className="card summary">
          <div className="row">
            <h1 className="truncate" title={row.factor}>{row.factor}</h1>
            <span className="tag">单因子</span>
            <small className="ml-auto">持有周期</small>
            <div className="tabs">
              {horizons.map((n) => (
                <Button
                  key={n}
                  size="sm"
                  variant="ghost"
                  aria-pressed={n === horizon}
                  onClick={() => {
                    setFactor(row.factor)
                    setPeriod(n)
                  }}
                >
                  {n}D
                </Button>
              ))}
            </div>
          </div>
          <div className="metrics">
            {[
              ["Rank IC 均值", fmt(row.ic, true)],
              ["ICIR", fmt(row.icir)],
              ["IC 正向率", fmt(row.positive, true)],
              ["有效交易日", row.days.toLocaleString("en-US")],
            ].map(([title, value]) => (
              <div key={title}>
                <small>{title}</small>
                <strong>{value}</strong>
              </div>
            ))}
          </div>
        </section>
        {detail.value ? (
          <Charts data={detail.value} />
        ) : (
          <div className="card notice" role="status">
            {detail.error || "正在读取回测明细…"}
          </div>
        )}
      </main>
    </div>
  )
}

function App() {
  const [version, refresh] = useState(0)
  const { value: runs, error } = useApi<Run[]>("/api/runs", version)
  const [id, setId] = useState("")
  const run = runs?.find((r) => r.id === id) ?? runs?.[0]
  return (
    <>
      <header>
        <div className="wrap row">
          <div className="logo">
            <svg width="34" height="34" viewBox="0 0 34 34" aria-hidden="true">
              <rect width="34" height="34" rx="9" fill="#00a58e" />
              <path d="M6 25 16 7h3l9 18h-5l-6-12-6 12Z" fill="white" />
              <path d="M15 25l4-7 3 7Z" fill="#95ffe0" />
            </svg>
            AlphaMaker
          </div>
          <span className="location">因子研究</span>
          <div className="source">
            <Database size={15} />
            本地回测
          </div>
          <Button
            variant="ghost"
            size="icon-sm"
            title="刷新回测数据"
            aria-label="刷新回测数据"
            onClick={() => refresh((v) => v + 1)}
          >
            <RefreshCw />
          </Button>
        </div>
      </header>
      <div className="wrap">
        {run ? (
          <>
            <div className="toolbar row">
              <h1>因子看板</h1>
              <div className="selector">
                <Layers3 size={16} />
                <select
                  aria-label="回测批次"
                  title={run.id}
                  value={run.id}
                  onChange={(e) => setId(e.target.value)}
                >
                  {runs!.map((r) => (
                    <option key={r.id} value={r.id}>
                      {label(r.id)}{" "}
                      {runs!.filter((x) => label(x.id) === label(r.id)).length > 1
                        ? dateRange(r.id)
                        : ""}
                    </option>
                  ))}
                </select>
                <ChevronDown size={16} />
              </div>
              <div className="date">
                <CalendarDays size={16} />
                {dateRange(run.id) || "自定义批次"}
              </div>
            </div>
            <Research run={run} version={version} />
          </>
        ) : (
          <p className="notice" role="status">
            {error
              ? "读取回测失败，请检查 FastAPI 服务和回测文件"
              : runs
                ? "未找到回测，请先运行 PrismAlpha 回测"
                : "正在加载因子…"}
          </p>
        )}
      </div>
    </>
  )
}

createRoot(document.getElementById("root")!).render(<App />)
