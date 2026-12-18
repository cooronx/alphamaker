import { useEffect, useRef, useState } from "react"
import { BarChart3, ChartSpline, Maximize2, Minimize2 } from "lucide-react"
import * as echarts from "echarts/core"
import { LineChart, BarChart } from "echarts/charts"
import { DataZoomComponent, GridComponent, LegendComponent, TooltipComponent } from "echarts/components"
import { CanvasRenderer } from "echarts/renderers"
import { Button } from "@/components/ui/button"

echarts.use([
  LineChart,
  BarChart,
  GridComponent,
  LegendComponent,
  TooltipComponent,
  DataZoomComponent,
  CanvasRenderer,
])

const indicators = {
  total_return: "累计收益",
  annualized_return: "年化收益",
  max_drawdown: "最大回撤",
  sharpe: "夏普比率",
  daily_turnover: "日均单边换手率",
  rebalance_turnover: "调仓日平均单边换手率",
}
type Indicator = keyof typeof indicators
type Value = number | null
type Point = [string, Value]
export type Detail = {
  performance: Record<string, Record<Indicator, Value>>
  groups: Record<string, [string, Value, Value, Value][]>
  ic: Point[]
  benchmarks: Record<string, { nav: number[]; annual: number; excess: Record<string, Value> }>
  benchmark: string
  returns: Record<string, Value>
}

export function fmt(n: Value, pct = false) {
  return n == null ? "—" : pct ? (100 * n).toFixed(2) + "%" : n.toFixed(3)
}

function Chart({ option, title }: { option: echarts.EChartsCoreOption; title: string }) {
  const el = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const chart = echarts.init(el.current!)
    chart.setOption(option)
    const observer = new ResizeObserver(() => chart.resize())
    observer.observe(el.current!)
    return () => {
      observer.disconnect()
      chart.dispose()
    }
  }, [option])
  return <div className="plot" ref={el} role="img" aria-label={title} />
}

const teal = "#009780"
const blue = "#4675e8"
const colors = [
  "#4877eb",
  "#8592fa",
  "#ac85df",
  "#ce76ac",
  "#ed9950",
  "#deb348",
  "#88b849",
  "#49b6cf",
  "#4bb69a",
  teal,
]

function axes(labels: string[], pct: boolean, zoom = false) {
  return {
    animation: false,
    grid: { left: 10, right: 36, top: 48, bottom: zoom ? 55 : 12, containLabel: true },
    tooltip: {
      trigger: "axis",
      confine: true,
      order: "valueDesc",
      renderMode: "richText",
      valueFormatter: (n: Value) => fmt(n, pct),
    },
    legend: {
      left: 10,
      top: 6,
      icon: "roundRect",
      itemWidth: 13,
      itemHeight: 4,
      itemGap: 17,
      type: "scroll",
      textStyle: { color: "#516179", fontSize: 12 },
    },
    xAxis: {
      type: "category",
      data: labels,
      boundaryGap: false,
      axisLine: { show: false },
      axisTick: { show: false },
      axisLabel: { color: "#77859b", hideOverlap: true, formatter: (v: string) => v.slice(0, 7) },
    },
    yAxis: {
      type: "value",
      scale: true,
      splitNumber: 4,
      axisLabel: { color: "#77859b", formatter: (n: number) => (pct ? +(n * 100).toFixed(2) + "%" : n) },
      splitLine: { lineStyle: { color: "#e8edf3", type: "dashed" } },
    },
    dataZoom: zoom
      ? [
          {
            type: "slider",
            height: 20,
            bottom: 9,
            borderColor: "transparent",
            backgroundColor: "#f1f5fa",
            fillerColor: "rgba(0,151,128,.12)",
            handleStyle: { color: teal },
            brushSelect: false,
            showDetail: false,
          },
        ]
      : [],
  }
}

function line(name: string, data: Value[], color: string, width = 1.7) {
  return { type: "line", name, data, showSymbol: false, itemStyle: { color }, lineStyle: { width } }
}

const indices: Record<string, [string, string]> = {
  "000300.XSHG": ["沪深300", "#475569"],
  "000905.XSHG": ["中证500", "#a855f7"],
  "000852.XSHG": ["中证1000", "#dc4963"],
  "000985.XSHG": ["中证全指", "#147ba1"],
}

function indexLabel(code: string) {
  return indices[code]?.[0] ?? code
}

type Comparison = { data: Detail; active: string[] }

function Performance({ data, active }: Comparison) {
  return (
    <table className="performance" aria-label="Q1 和 Q10 组合表现">
      <thead>
        <tr>
          <th scope="col">组合指标</th>
          <th scope="col">Q1</th>
          <th scope="col">Q10</th>
        </tr>
      </thead>
      <tbody>
        {(Object.keys(indicators) as Indicator[]).map((key) => (
          <tr key={key}>
            <th scope="row">{indicators[key]}</th>
            {["Q1", "Q10"].map((group) => {
              const value = data.performance[group]?.[key]
              return (
                <td key={group}>
                  {value == null ? "—" : key === "sharpe" ? value.toFixed(2) : fmt(value, true)}
                </td>
              )
            })}
          </tr>
        ))}
        {active.map((code) => {
          const { annual, excess } = data.benchmarks[code]
          return (
            <tr key={code}>
              <th scope="row">
                {indexLabel(code)} · 超额年化收益
                <span className="block text-xs text-slate-500">基准年化收益 {fmt(annual, true)}</span>
              </th>
              <td>{fmt(excess.Q1, true)}</td>
              <td>{fmt(excess.Q10, true)}</td>
            </tr>
          )
        })}
      </tbody>
    </table>
  )
}

function Portfolio({ data, active }: Comparison) {
  const [mode, setMode] = useState(0)
  const [all, setAll] = useState(false)
  const [large, setLarge] = useState(false)
  const tabs = ["累计净值", "回撤", "换手率"]
  const names = Object.keys(data.groups).sort((a, b) => +a.slice(1) - +b.slice(1))
  const turnover = mode === 2
  const rows = (key: string) =>
    turnover ? data.groups[key].filter((r) => r[3] != null) : data.groups[key]
  const dates = rows(names[0]).map((r) => r[0])
  const series: object[] = []
  names.forEach((key, i) => {
    const edge = i === 0 || i === names.length - 1
    if (!all && !edge && (turnover || i !== Math.floor((names.length - 1) / 2))) return
    const color = colors[i % 10]
    if (turnover) {
      const points: Point[] = rows(key).map((r) => [r[0], r[3]])
      series.push(
        {
          ...line(key + " 单边换手率", points.map((p) => p[1]), color),
          lineStyle: { width: 1.2, opacity: 0.4 },
          showSymbol: points.length === 1,
        },
        line(key + " 20次均值", rolling(points), color, 2.2),
      )
    } else {
      series.push(line(key, data.groups[key].map((r) => r[mode + 1] as Value), color,
        i === names.length - 1 ? 2.2 : 1.6))
    }
  })
  if (!mode) {
    for (const code of active) {
      series.push({
        ...line(indexLabel(code), data.benchmarks[code].nav, indices[code]?.[1] ?? "#64748b"),
        lineStyle: { type: "dashed", width: 1.7 },
      })
    }
  }
  useEffect(() => {
    const esc = (e: KeyboardEvent) => {
      if (e.key === "Escape") setLarge(false)
    }
    document.addEventListener("keydown", esc)
    return () => document.removeEventListener("keydown", esc)
  }, [])
  return (
    <section className={"card portfolio" + (large ? " enlarged" : "")}>
      <div className="row chart-head">
        <h2>
          <ChartSpline />
          分组表现
        </h2>
        <div className="tabs">
          {tabs.map((item, i) => (
            <Button
              key={item}
              variant="ghost"
              size="sm"
              aria-pressed={mode === i}
              onClick={() => setMode(i)}
            >
              {item}
            </Button>
          ))}
        </div>
        <label className="all">
          <input type="checkbox" checked={all} onChange={(e) => setAll(e.target.checked)} />
          全部分组
        </label>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={large ? "还原" : "放大图表"}
          onClick={() => setLarge(!large)}
        >
          {large ? <Minimize2 /> : <Maximize2 />}
        </Button>
      </div>
      {turnover && (
        <p className="mx-5 mb-1 text-xs text-slate-500">
          仅显示调仓日（含首次建仓） · 浅线为当次单边换手率，深线为最近 20 次调仓均值
        </p>
      )}
      <Chart title={tabs[mode]} option={{ ...axes(dates, mode !== 0, true), series }} />
    </section>
  )
}

function rolling(points: Point[]) {
  let sum = 0,
    count = 0
  return points.map(([, v], i) => {
    const old = points[i - 20]?.[1]
    if (v != null) {
      sum += v
      count++
    }
    if (old != null) {
      sum -= old
      count--
    }
    return count === 20 ? sum / 20 : null
  })
}

export function Charts({ data, selected, onSelect }: {
  data: Detail
  selected: string[]
  onSelect: (codes: string[]) => void
}) {
  const codes = Object.keys(data.benchmarks).sort()
  const active = codes.filter((code) => selected.includes(code))
  if (!active.length) active.push(data.benchmark)
  const groups = Object.keys(data.returns).sort((a, b) => +a.slice(1) - +b.slice(1))
  const bar = axes(groups, true)
  const [cumulative, setCumulative] = useState(false)
  let sum = 0
  return (
    <>
      <section className="card px-4 py-2 sm:px-6">
        <div className="flex flex-wrap items-center gap-3 border-b border-slate-100 py-2 text-sm">
          <span className="text-slate-500">对比基准（可多选）</span>
          {codes.map((code) => {
            const checked = active.includes(code)
            return (
              <label key={code} className="flex cursor-pointer items-center gap-1.5">
                <input
                  type="checkbox"
                  style={{ accentColor: indices[code]?.[1] }}
                  checked={checked}
                  disabled={checked && active.length === 1}
                  onChange={() => onSelect(checked ? active.filter((v) => v !== code) : [...active, code])}
                />
                {indexLabel(code)}
              </label>
            )
          })}
        </div>
        <Performance data={data} active={active} />
      </section>
      <Portfolio data={data} active={active} />
      <div className="pair">
        <section className="card">
          <div className="row chart-head">
            <h2>
              <ChartSpline />
              Rank IC
            </h2>
            <div className="tabs ml-auto">
              {["每日", "累计"].map((label, i) => (
                <Button
                  key={label}
                  variant="ghost"
                  size="sm"
                  aria-pressed={cumulative === !!i}
                  onClick={() => setCumulative(!!i)}
                >
                  {label}
                </Button>
              ))}
            </div>
          </div>
          <Chart
            title="Rank IC"
            option={{
              ...axes(
                data.ic.map((r) => r[0]),
                !cumulative,
              ),
              series: cumulative
                ? [
                    line(
                      "累计 Rank IC",
                      data.ic.map(([, v]) => (v == null ? null : (sum += v))),
                      teal,
                    ),
                  ]
                : [
                    line(
                      "每日 IC",
                      data.ic.map((r) => r[1]),
                      "#a5c2f6",
                      1,
                    ),
                    line("20 日均值", rolling(data.ic), teal, 2),
                  ],
            }}
          />
        </section>
        <section className="card">
          <div className="row chart-head">
            <h2>
              <BarChart3 />
              分层平均收益
            </h2>
            <small className="ml-auto">持有期收益 · 费前</small>
          </div>
          <Chart
            title="分层平均收益"
            option={{
              ...bar,
              grid: { ...bar.grid, top: 23 },
              legend: { show: false },
              xAxis: { ...bar.xAxis, boundaryGap: true },
              yAxis: { ...bar.yAxis, scale: false },
              series: [
                {
                  type: "bar",
                  name: "平均收益",
                  barMaxWidth: 32,
                  data: groups.map((q, i) => ({
                    value: data.returns[q],
                    itemStyle: {
                      color: i === 0 ? blue : i === groups.length - 1 ? teal : "#87cfc4",
                      borderRadius: 3,
                    },
                  })),
                },
              ],
            }}
          />
        </section>
      </div>
    </>
  )
}
