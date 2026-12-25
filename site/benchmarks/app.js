(() => {
  const SVG_NS = "http://www.w3.org/2000/svg";
  const CHART_WIDTH = 940;
  const IMPLEMENTATION_COLORS = {
    parpar: "#2563eb",
    ref: "#7c3aed",
    turbo: "#dc2626",
  };
  const RUNNER_COLORS = ["#2563eb", "#0891b2", "#dc2626", "#7c3aed", "#ca8a04", "#16a34a"];
  const OPERATION_ORDER = [
    "create-multi",
    "create-single",
    "verify-multi",
    "verify-single",
    "repair-corrupt",
    "scan-misalign",
  ];
  const IMPLEMENTATION_ORDER = ["parpar", "ref", "turbo"];

  let latest = null;
  let history = null;

  const state = {
    comparisonOperation: "create-multi",
    comparisonMetric: "wall",
    kernelRunner: "",
    kernelOperation: "create-single",
    kernelMetric: "wall",
    historyOperation: "create-multi",
    historyImplementation: "parpar",
    historyMetric: "wall",
  };

  function el(name, className, text) {
    const node = document.createElement(name);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function svgEl(name, attrs = {}, text) {
    const node = document.createElementNS(SVG_NS, name);
    for (const [key, value] of Object.entries(attrs)) {
      node.setAttribute(key, String(value));
    }
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function makeSvg(width, height, label) {
    const svg = svgEl("svg", {
      viewBox: `0 0 ${width} ${height}`,
      role: "img",
      "aria-label": label,
    });
    svg.appendChild(svgEl("title", {}, label));
    return svg;
  }

  function fmt(value) {
    if (!Number.isFinite(value)) return "—";
    if (value >= 100) return value.toFixed(0);
    if (value >= 10) return value.toFixed(1);
    return value.toFixed(2);
  }

  function tickScale(maxValue) {
    if (!Number.isFinite(maxValue) || maxValue <= 0) {
      return { top: 1, ticks: [0, 0.25, 0.5, 0.75, 1] };
    }
    const raw = maxValue / 4;
    const magnitude = 10 ** Math.floor(Math.log10(raw));
    const normalized = raw / magnitude;
    const multiplier = normalized <= 1 ? 1 : normalized <= 2 ? 2 : normalized <= 5 ? 5 : 10;
    const step = multiplier * magnitude;
    const count = Math.ceil(maxValue / step);
    const ticks = [];
    for (let i = 0; i <= count; i += 1) ticks.push(i * step);
    return { top: count * step, ticks };
  }

  function emptyState(message) {
    return el("div", "empty-state", message);
  }

  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function fetchJson(path) {
    return fetch(path).then((response) => {
      if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`);
      return response.json();
    });
  }

  function orderedKeys(keys, preferred) {
    const rest = keys.filter((key) => !preferred.includes(key)).sort();
    return preferred.filter((key) => keys.includes(key)).concat(rest);
  }

  function operationKeys() {
    return orderedKeys(Object.keys(latest.operations || {}), OPERATION_ORDER);
  }

  function implementationKeys() {
    return orderedKeys(Object.keys(latest.implementations || {}), IMPLEMENTATION_ORDER);
  }

  function fillSelect(select, entries) {
    clear(select);
    for (const [value, label] of entries) {
      const option = el("option", "", label);
      option.value = value;
      select.appendChild(option);
    }
  }

  function operationEntries() {
    return operationKeys().map((key) => [key, latest.operations[key] || key]);
  }

  function implementationEntries() {
    return implementationKeys().map((key) => [key, latest.implementations[key] || key]);
  }

  function runnerEntries() {
    return latest.artifacts.map((artifact) => [artifact.runner, artifact.runner_name]);
  }

  function metricLabel(metric) {
    return metric === "cpu" ? "cpu time" : "wall time";
  }

  function renderLegend(container, entries) {
    const legend = el("div", "legend");
    for (const [label, color] of entries) {
      const item = el("span", "legend-item");
      const swatch = el("span", "legend-swatch");
      swatch.style.background = color;
      item.appendChild(swatch);
      item.appendChild(document.createTextNode(label));
      legend.appendChild(item);
    }
    container.appendChild(legend);
  }

  function addYAxis(svg, scale, left, top, height, width) {
    for (const tick of scale.ticks) {
      const y = top + height - (tick / scale.top) * height;
      svg.appendChild(svgEl("line", {
        class: "grid-line", x1: left, x2: left + width, y1: y, y2: y,
      }));
      svg.appendChild(svgEl("text", {
        x: left - 8, y: y + 4, "text-anchor": "end",
      }, fmt(tick)));
    }
    svg.appendChild(svgEl("line", {
      class: "axis-line", x1: left, x2: left, y1: top, y2: top + height,
    }));
  }

  function addXAxis(svg, scale, left, top, width, height) {
    for (const tick of scale.ticks) {
      const x = left + (tick / scale.top) * width;
      svg.appendChild(svgEl("line", {
        class: "grid-line", x1: x, x2: x, y1: top, y2: top + height,
      }));
      svg.appendChild(svgEl("text", {
        x, y: top + height + 18, "text-anchor": "middle",
      }, fmt(tick)));
    }
    svg.appendChild(svgEl("line", {
      class: "axis-line", x1: left, x2: left + width, y1: top + height, y2: top + height,
    }));
  }

  function renderComparison() {
    const container = document.getElementById("comparison-chart");
    const tableContainer = document.getElementById("comparison-table");
    clear(container);
    clear(tableContainer);

    const metric = state.comparisonMetric;
    const rows = latest.results.filter((row) => (
      row.variant === "baseline" && row.operation === state.comparisonOperation
    ));
    if (!rows.length) {
      container.appendChild(emptyState("No comparison results for this operation."));
      return;
    }

    const runnerOrder = latest.artifacts.map((artifact) => artifact.runner);
    const runners = [...new Set(rows.map((row) => row.runner))]
      .sort((a, b) => runnerOrder.indexOf(a) - runnerOrder.indexOf(b));
    const implementations = orderedKeys(
      [...new Set(rows.map((row) => row.implementation))],
      IMPLEMENTATION_ORDER,
    );
    const rowMap = new Map(rows.map((row) => [`${row.runner}|${row.implementation}`, row]));
    const maxValue = Math.max(...rows.map((row) => row[metric]));
    const scale = tickScale(maxValue);

    const height = 340;
    const margin = { top: 18, right: 18, bottom: 54, left: 54 };
    const plotWidth = CHART_WIDTH - margin.left - margin.right;
    const plotHeight = height - margin.top - margin.bottom;
    const svg = makeSvg(
      CHART_WIDTH,
      height,
      `${latest.operations[state.comparisonOperation]} ${metricLabel(metric)} comparison`,
    );
    addYAxis(svg, scale, margin.left, margin.top, plotHeight, plotWidth);

    const groupWidth = plotWidth / runners.length;
    const gap = 6;
    const barWidth = Math.min(30, (groupWidth * 0.68 - gap * (implementations.length - 1)) / implementations.length);
    runners.forEach((runner, runnerIndex) => {
      const groupX = margin.left + runnerIndex * groupWidth;
      const usedWidth = barWidth * implementations.length + gap * (implementations.length - 1);
      const startX = groupX + (groupWidth - usedWidth) / 2;
      implementations.forEach((implementation, implementationIndex) => {
        const row = rowMap.get(`${runner}|${implementation}`);
        if (!row) return;
        const value = row[metric];
        const barHeight = (value / scale.top) * plotHeight;
        const x = startX + implementationIndex * (barWidth + gap);
        const y = margin.top + plotHeight - barHeight;
        const rect = svgEl("rect", {
          x, y, width: barWidth, height: barHeight, fill: IMPLEMENTATION_COLORS[implementation] || "#64748b",
        });
        rect.appendChild(svgEl("title", {}, `${row.runner_name} ${row.implementation_name}: ${fmt(value)} s`));
        svg.appendChild(rect);
        svg.appendChild(svgEl("text", {
          x: x + barWidth / 2,
          y: y - 4,
          "text-anchor": "middle",
        }, fmt(value)));
      });
      const runnerName = rows.find((row) => row.runner === runner)?.runner_name || runner;
      svg.appendChild(svgEl("text", {
        class: "axis-label",
        x: groupX + groupWidth / 2,
        y: margin.top + plotHeight + 28,
        "text-anchor": "middle",
      }, runnerName));
    });
    svg.appendChild(svgEl("line", {
      class: "axis-line",
      x1: margin.left,
      x2: margin.left + plotWidth,
      y1: margin.top + plotHeight,
      y2: margin.top + plotHeight,
    }));
    container.appendChild(svg);
    renderLegend(container, implementations.map((implementation) => [
      latest.implementations[implementation] || implementation,
      IMPLEMENTATION_COLORS[implementation] || "#64748b",
    ]));
    renderComparisonTable(tableContainer, runners, implementations, rowMap, metric);
  }

  function renderComparisonTable(container, runners, implementations, rowMap, metric) {
    const table = el("table");
    const thead = el("thead");
    const headRow = el("tr");
    headRow.appendChild(el("th", "", "Runner"));
    for (const implementation of implementations) {
      headRow.appendChild(el("th", "", latest.implementations[implementation] || implementation));
    }
    thead.appendChild(headRow);
    table.appendChild(thead);

    const tbody = el("tbody");
    runners.forEach((runner) => {
      const tr = el("tr");
      const first = rowMap.get(`${runner}|${implementations[0]}`) ||
        implementations.map((implementation) => rowMap.get(`${runner}|${implementation}`)).find(Boolean);
      tr.appendChild(el("td", "", first?.runner_name || runner));
      implementations.forEach((implementation) => {
        const row = rowMap.get(`${runner}|${implementation}`);
        tr.appendChild(el("td", "", row ? `${fmt(row[metric])} s` : "—"));
      });
      tbody.appendChild(tr);
    });
    table.appendChild(tbody);
    container.appendChild(table);
    const note = el("p", "muted table-note", `${metricLabel(metric)} in seconds; lower is better`);
    container.appendChild(note);
  }

  function renderKernel() {
    const container = document.getElementById("kernel-chart");
    const unsupported = document.getElementById("kernel-unsupported");
    clear(container);
    clear(unsupported);

    const metric = state.kernelMetric;
    const rows = latest.results.filter((row) => (
      row.variant === "method" &&
      row.runner === state.kernelRunner &&
      row.operation === state.kernelOperation
    ));
    if (!rows.length) {
      container.appendChild(emptyState("No forced-method results for this runner."));
      return;
    }
    rows.sort((a, b) => a[metric] - b[metric] || a.method.localeCompare(b.method));

    const maxValue = Math.max(...rows.map((row) => row[metric]));
    const scale = tickScale(maxValue);
    const rowHeight = 28;
    const margin = { top: 12, right: 74, bottom: 42, left: 190 };
    const plotWidth = CHART_WIDTH - margin.left - margin.right;
    const plotHeight = rows.length * rowHeight;
    const height = margin.top + plotHeight + margin.bottom;
    const svg = makeSvg(
      CHART_WIDTH,
      height,
      `${latest.operations[state.kernelOperation]} kernel sweep on ${state.kernelRunner}`,
    );
    addXAxis(svg, scale, margin.left, margin.top, plotWidth, plotHeight);

    rows.forEach((row, index) => {
      const y = margin.top + index * rowHeight;
      const width = (row[metric] / scale.top) * plotWidth;
      svg.appendChild(svgEl("text", {
        class: "axis-label",
        x: margin.left - 10,
        y: y + rowHeight / 2 + 4,
        "text-anchor": "end",
      }, row.method));
      const rect = svgEl("rect", {
        x: margin.left,
        y: y + 4,
        width,
        height: rowHeight - 9,
        fill: IMPLEMENTATION_COLORS.parpar,
      });
      rect.appendChild(svgEl("title", {}, `${row.method}: ${fmt(row[metric])} s`));
      svg.appendChild(rect);
      svg.appendChild(svgEl("text", {
        x: margin.left + width + 7,
        y: y + rowHeight / 2 + 4,
      }, `${fmt(row[metric])} s`));
    });
    container.appendChild(svg);

    const successful = new Set(rows.map((row) => row.method));
    const failed = [...new Set(latest.failures
      .filter((row) => (
        row.variant === "method" &&
        row.runner === state.kernelRunner &&
        row.operation === state.kernelOperation &&
        !successful.has(row.method)
      ))
      .map((row) => row.method))].sort();
    if (failed.length) {
      const details = el("details", "inline-details");
      details.appendChild(el("summary", "", `${failed.length} kernels not available on this runner`));
      details.appendChild(el("p", "muted", failed.join(", ")));
      unsupported.appendChild(details);
    }
  }

  function runnerDisplayName(slug) {
    return latest.artifacts.find((artifact) => artifact.runner === slug)?.runner_name || slug;
  }

  function renderHistory() {
    const container = document.getElementById("history-chart");
    const note = document.getElementById("history-note");
    clear(container);
    note.textContent = "";

    const runs = (history?.runs || []).slice().sort((a, b) => Number(a.id) - Number(b.id));
    const metricIndex = state.historyMetric === "cpu" ? 4 : 3;
    const series = new Map();
    runs.forEach((run, runIndex) => {
      for (const row of run.results || []) {
        const [runner, operation, implementation] = row;
        if (operation !== state.historyOperation || implementation !== state.historyImplementation) continue;
        if (!series.has(runner)) series.set(runner, []);
        series.get(runner).push({
          x: runIndex,
          y: row[metricIndex],
          run,
        });
      }
    });

    const pointCount = [...series.values()].reduce((sum, points) => sum + points.length, 0);
    if (!pointCount) {
      container.appendChild(emptyState("No history for this selection yet."));
      return;
    }

    const maxValue = Math.max(...[...series.values()].flat().map((point) => point.y));
    const scale = tickScale(maxValue);
    const height = 320;
    const margin = { top: 18, right: 22, bottom: 54, left: 54 };
    const plotWidth = CHART_WIDTH - margin.left - margin.right;
    const plotHeight = height - margin.top - margin.bottom;
    const svg = makeSvg(
      CHART_WIDTH,
      height,
      `${latest.operations[state.historyOperation]} ${state.historyImplementation} history`,
    );
    addYAxis(svg, scale, margin.left, margin.top, plotHeight, plotWidth);

    const xFor = (index) => {
      if (runs.length === 1) return margin.left + plotWidth / 2;
      return margin.left + (index / (runs.length - 1)) * plotWidth;
    };
    const yFor = (value) => margin.top + plotHeight - (value / scale.top) * plotHeight;

    [...series.keys()].sort().forEach((runner, seriesIndex) => {
      const color = RUNNER_COLORS[seriesIndex % RUNNER_COLORS.length];
      const points = series.get(runner).sort((a, b) => a.x - b.x);
      if (points.length > 1) {
        const path = points.map((point, index) => (
          `${index === 0 ? "M" : "L"}${xFor(point.x).toFixed(2)},${yFor(point.y).toFixed(2)}`
        )).join(" ");
        svg.appendChild(svgEl("path", {
          d: path,
          fill: "none",
          stroke: color,
          "stroke-width": 2,
        }));
      }
      for (const point of points) {
        const circle = svgEl("circle", {
          cx: xFor(point.x),
          cy: yFor(point.y),
          r: 4,
          fill: color,
        });
        const sha = String(point.run.sha || "").slice(0, 8);
        circle.appendChild(svgEl("title", {}, `${runnerDisplayName(runner)} ${sha}: ${fmt(point.y)} s`));
        svg.appendChild(circle);
      }
    });

    const xLabelCount = Math.min(5, runs.length);
    const labelIndexes = new Set();
    for (let i = 0; i < xLabelCount; i += 1) {
      labelIndexes.add(Math.round((i / Math.max(1, xLabelCount - 1)) * (runs.length - 1)));
    }
    [...labelIndexes].sort((a, b) => a - b).forEach((index) => {
      const sha = String(runs[index]?.sha || "").slice(0, 7);
      svg.appendChild(svgEl("text", {
        x: xFor(index),
        y: margin.top + plotHeight + 28,
        "text-anchor": "middle",
      }, sha));
    });
    svg.appendChild(svgEl("line", {
      class: "axis-line",
      x1: margin.left,
      x2: margin.left + plotWidth,
      y1: margin.top + plotHeight,
      y2: margin.top + plotHeight,
    }));
    container.appendChild(svg);
    renderLegend(container, [...series.keys()].sort().map((runner, index) => [
      runnerDisplayName(runner),
      RUNNER_COLORS[index % RUNNER_COLORS.length],
    ]));

    if (runs.length < 2) {
      note.textContent = "Trend lines become meaningful after the next published benchmark run.";
    }
  }

  function renderRunnerDetails() {
    const container = document.getElementById("runner-details");
    clear(container);
    const list = el("div", "runner-details");
    for (const artifact of latest.artifacts) {
      const details = el("details");
      const summary = el("summary", "", `${artifact.runner_name} - ${artifact.results} results, ${artifact.failures} unsupported-method failures`);
      const pre = el("pre", "", artifact.runner_info || "No runner identification was captured for this artifact.");
      details.appendChild(summary);
      details.appendChild(pre);
      list.appendChild(details);
    }
    container.appendChild(list);
  }

  function renderMetadata() {
    const node = document.getElementById("run-meta");
    clear(node);
    node.appendChild(document.createTextNode(`Updated ${latest.generated_at.replace("T", " ").replace("Z", " UTC")} from commit `));
    const commit = el("a", "", String(latest.run.sha || "unknown").slice(0, 10));
    commit.href = `${latest.repository}/commit/${latest.run.sha}`;
    node.appendChild(commit);
    if (latest.run.url) {
      node.appendChild(document.createTextNode(" - "));
      const run = el("a", "", "CI run");
      run.href = latest.run.url;
      node.appendChild(run);
    }
  }

  function renderAll() {
    renderMetadata();
    renderComparison();
    renderKernel();
    renderHistory();
    renderRunnerDetails();
  }

  function populateControls() {
    fillSelect(document.getElementById("comparison-operation"), operationEntries());
    fillSelect(document.getElementById("history-operation"), operationEntries());
    fillSelect(document.getElementById("history-implementation"), implementationEntries());
    fillSelect(document.getElementById("kernel-runner"), runnerEntries());

    if (!runnerEntries().some(([runner]) => runner === state.kernelRunner)) {
      state.kernelRunner = latest.artifacts.find((artifact) => artifact.runner === "azure-x64")?.runner ||
        latest.artifacts[0]?.runner || "";
    }

    const bindings = [
      ["comparison-operation", "comparisonOperation"],
      ["comparison-metric", "comparisonMetric"],
      ["kernel-runner", "kernelRunner"],
      ["kernel-operation", "kernelOperation"],
      ["kernel-metric", "kernelMetric"],
      ["history-operation", "historyOperation"],
      ["history-implementation", "historyImplementation"],
      ["history-metric", "historyMetric"],
    ];
    for (const [id, key] of bindings) {
      const select = document.getElementById(id);
      select.value = state[key];
      select.addEventListener("change", () => {
        state[key] = select.value;
        renderAll();
      });
    }
  }

  async function init() {
    try {
      [latest, history] = await Promise.all([
        fetchJson("data/latest.json"),
        fetchJson("data/history.json"),
      ]);
      populateControls();
      renderAll();
    } catch (error) {
      const node = document.getElementById("run-meta");
      node.textContent = `Benchmark data could not be loaded: ${error.message}`;
    }
  }

  init();
})();
