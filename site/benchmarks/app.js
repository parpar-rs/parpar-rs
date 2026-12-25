(() => {
  const SVG_NS = "http://www.w3.org/2000/svg";
  const CHART_WIDTH = 940;
  const IMPLEMENTATION_COLORS = {
    "parpar-rs": "#2563eb",
    "upstream-parpar": "#7c3aed",
    "par2cmdline-turbo": "#dc2626",
  };
  const IMPLEMENTATION_ORDER = ["parpar-rs", "upstream-parpar", "par2cmdline-turbo"];
  const OPERATION_ORDER = [
    "create-multi",
    "create-single",
    "verify-single",
    "verify-multi",
    "repair-corrupt",
    "scan-misalign",
  ];
  const SPEEDUP_POSITIVE = "#16a34a";
  const SPEEDUP_NEGATIVE = "#dc2626";

  let benchmarkData = null;
  let publishData = null;
  let resultIndex = new Map();
  let systemsById = new Map();
  let operationsById = new Map();
  let implementationsById = new Map();
  let datasetsById = new Map();

  const state = {
    comparisonOperation: "create-multi",
    comparisonMetric: "wall",
    speedupOperation: "create-multi",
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

  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function emptyState(message) {
    return el("div", "empty-state", message);
  }

  function fmt(value) {
    if (!Number.isFinite(value)) return "-";
    if (value >= 100) return value.toFixed(0);
    if (value >= 10) return value.toFixed(1);
    return value.toFixed(2);
  }

  function fmtWall(value) {
    return value.toFixed(2);
  }

  function fmtCpu(value) {
    return value.toFixed(2).replace(/0+$/, "").replace(/\.$/, "");
  }

  function fmtMetric(value, metric) {
    return metric === "cpu" ? fmtCpu(value) : fmtWall(value);
  }

  function fmtSpeedup(value) {
    if (!Number.isFinite(value)) return "-";
    const precision = value >= 10 ? 1 : 2;
    const text = value.toFixed(precision).replace(/0+$/, "").replace(/\.$/, "");
    return `${text}x`;
  }

  function fmtTick(value) {
    return fmt(value).replace(/\.0+$/, "").replace(/(\.\d*?)0+$/, "$1");
  }

  function tickScale(maxValue) {
    if (!Number.isFinite(maxValue) || maxValue <= 0) {
      return { top: 1, ticks: [0, 0.25, 0.5, 0.75, 1] };
    }
    const raw = maxValue / 4;
    const magnitude = 10 ** Math.floor(Math.log10(raw));
    const normalized = raw / magnitude;
    const multiplier = normalized <= 1 ? 1 : normalized <= 2 ? 2 : normalized <= 2.5 ? 2.5 : normalized <= 3 ? 3 : normalized <= 5 ? 5 : 10;
    const step = multiplier * magnitude;
    const count = Math.ceil(maxValue / step);
    const ticks = [];
    for (let i = 0; i <= count; i += 1) ticks.push(i * step);
    return { top: count * step, ticks };
  }

  function fetchJson(path, optional = false) {
    return fetch(path).then((response) => {
      if (!response.ok) {
        if (optional) return null;
        throw new Error(`${path}: HTTP ${response.status}`);
      }
      return response.json();
    });
  }

  function orderedKeys(keys, preferred) {
    const rest = keys.filter((key) => !preferred.includes(key)).sort();
    return preferred.filter((key) => keys.includes(key)).concat(rest);
  }

  function fillSelect(select, entries, selected) {
    clear(select);
    for (const [value, label] of entries) {
      const option = el("option", "", label);
      option.value = value;
      select.appendChild(option);
    }
    select.value = selected;
  }

  function operationEntries(order = OPERATION_ORDER) {
    const ids = orderedKeys(benchmarkData.operations.map((operation) => operation.id), order);
    return ids.map((id) => [id, (operationsById.get(id) || {}).name || id]);
  }

  function resultFor(systemId, operation) {
    return resultIndex.get(`${systemId}|${operation}`);
  }

  function measurementValue(measurement, metric) {
    if (!measurement) return null;
    const value = measurement[metric];
    return Number.isFinite(value) ? value : null;
  }

  function measurementText(measurement) {
    if (!measurement) return "-";
    let text = `${fmtWall(measurement.wall)} s`;
    if (Number.isFinite(measurement.cpu)) text += ` (${fmtCpu(measurement.cpu)} cpu-s)`;
    return text;
  }

  function datasetShortLabel(system) {
    const dataset = datasetsById.get(system.dataset) || {};
    if (system.dataset === "full") return "full";
    if (system.dataset === "small") return "small";
    if (dataset.total) return dataset.total;
    if (dataset.single && /MiB|GiB/.test(dataset.single)) return dataset.single;
    return dataset.name || system.dataset;
  }

  function datasetLongLabel(system) {
    const dataset = datasetsById.get(system.dataset) || {};
    if (dataset.single && dataset.multi) return `${dataset.single} single, ${dataset.multi} multi`;
    if (dataset.total) return `${dataset.total} total`;
    return dataset.name || system.dataset;
  }

  function renderLegend(entries) {
    const legend = el("div", "legend");
    for (const [label, color] of entries) {
      const item = el("span", "legend-item");
      const swatch = el("span", "legend-swatch");
      swatch.style.background = color;
      item.appendChild(swatch);
      item.appendChild(document.createTextNode(label));
      legend.appendChild(item);
    }
    return legend;
  }

  function addYAxis(svg, scale, left, top, height, width) {
    for (const tick of scale.ticks) {
      const y = top + height - (tick / scale.top) * height;
      svg.appendChild(svgEl("line", {
        class: "grid-line", x1: left, x2: left + width, y1: y, y2: y,
      }));
      svg.appendChild(svgEl("text", {
        x: left - 8, y: y + 4, "text-anchor": "end",
      }, fmtTick(tick)));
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
      }, fmtTick(tick)));
    }
    svg.appendChild(svgEl("line", {
      class: "axis-line", x1: left, x2: left + width, y1: top + height, y2: top + height,
    }));
  }

  function renderComparison() {
    const chart = document.getElementById("comparison-chart");
    const tableContainer = document.getElementById("comparison-table");
    clear(chart);
    clear(tableContainer);

    const operation = state.comparisonOperation;
    const metric = state.comparisonMetric;
    const rows = benchmarkData.systems
      .map((system) => ({ system, result: resultFor(system.id, operation) }))
      .filter((entry) => entry.result);
    if (!rows.length) {
      chart.appendChild(emptyState("No results for this operation."));
      return;
    }

    const implementations = IMPLEMENTATION_ORDER.filter((implementation) => rows.some(({ result }) => (
      measurementValue(result.measurements[implementation], metric) !== null
    )));
    if (!implementations.length) {
      chart.appendChild(emptyState(`No ${metric} measurements for this operation.`));
      return;
    }

    const values = [];
    for (const { result } of rows) {
      for (const implementation of implementations) {
        const value = measurementValue(result.measurements[implementation], metric);
        if (value !== null) values.push(value);
      }
    }
    const scale = tickScale(Math.max(...values));
    const height = 410;
    const margin = { top: 24, right: 18, bottom: 104, left: 56 };
    const plotWidth = CHART_WIDTH - margin.left - margin.right;
    const plotHeight = height - margin.top - margin.bottom;
    const operationName = (operationsById.get(operation) || {}).name || operation;
    const svg = makeSvg(
      CHART_WIDTH,
      height,
      `${operationName} ${metric === "cpu" ? "cpu time" : "wall time"} comparison`,
    );
    addYAxis(svg, scale, margin.left, margin.top, plotHeight, plotWidth);
    svg.appendChild(svgEl("text", {
      class: "axis-label", x: margin.left, y: 14,
    }, "seconds"));

    const groupWidth = plotWidth / rows.length;
    const gap = 4;
    const barWidth = Math.max(5, Math.min(
      24,
      (groupWidth * 0.72 - gap * (implementations.length - 1)) / implementations.length,
    ));

    rows.forEach(({ system, result }, rowIndex) => {
      const groupX = margin.left + rowIndex * groupWidth;
      const usedWidth = barWidth * implementations.length + gap * (implementations.length - 1);
      const startX = groupX + (groupWidth - usedWidth) / 2;
      implementations.forEach((implementation, implementationIndex) => {
        const measurement = result.measurements[implementation];
        const value = measurementValue(measurement, metric);
        if (value === null) return;
        const barHeight = (value / scale.top) * plotHeight;
        const x = startX + implementationIndex * (barWidth + gap);
        const y = margin.top + plotHeight - barHeight;
        const rect = svgEl("rect", {
          x,
          y,
          width: barWidth,
          height: barHeight,
          fill: IMPLEMENTATION_COLORS[implementation] || "#64748b",
        });
        const implementationName = (implementationsById.get(implementation) || {}).name || implementation;
        rect.appendChild(svgEl("title", {}, `${system.result_name}, ${implementationName}: ${fmtMetric(value, metric)} s`));
        svg.appendChild(rect);
      });

      const labelX = groupX + groupWidth / 2;
      const labelY = height - margin.bottom + 18;
      svg.appendChild(svgEl("text", {
        x: labelX,
        y: labelY,
        "text-anchor": "end",
        transform: `rotate(-32 ${labelX} ${labelY})`,
      }, system.result_name));
    });

    chart.appendChild(renderLegend(implementations.map((implementation) => [
      (implementationsById.get(implementation) || {}).name || implementation,
      IMPLEMENTATION_COLORS[implementation] || "#64748b",
    ])));
    chart.appendChild(svg);
    renderComparisonTable(tableContainer, rows, implementations);
  }

  function appendMeasurementNotes(container, rows) {
    const notedRows = rows.filter(({ result }) => result.notes);
    if (!notedRows.length) return;
    const box = el("div", "measurement-notes");
    box.appendChild(el("strong", "", "Measurement notes"));
    const list = el("ul");
    for (const { system, result } of notedRows) {
      list.appendChild(el("li", "", `${system.result_name}: ${result.notes}`));
    }
    box.appendChild(list);
    container.appendChild(box);
  }

  function renderComparisonTable(container, rows, implementations) {
    const table = el("table");
    const thead = el("thead");
    const headRow = el("tr");
    for (const label of ["system", "dataset", ...implementations.map((implementation) => (
      (implementationsById.get(implementation) || {}).name || implementation
    )), "winner"]) {
      headRow.appendChild(el("th", "", label));
    }
    thead.appendChild(headRow);
    table.appendChild(thead);

    const tbody = el("tbody");
    for (const { system, result } of rows) {
      const tr = el("tr");
      tr.appendChild(el("td", "", system.result_name));
      tr.appendChild(el("td", "", datasetShortLabel(system)));
      for (const implementation of implementations) {
        const td = el("td", result.best.includes(implementation) ? "best" : "", measurementText(result.measurements[implementation]));
        tr.appendChild(td);
      }
      const winners = result.best.map((implementation) => (
        (implementationsById.get(implementation) || {}).name || implementation
      ));
      tr.appendChild(el("td", "", winners.length ? winners.join(" / ") : "-"));
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    container.appendChild(table);
    appendMeasurementNotes(container, rows);
  }

  function speedupReferenceId(operation) {
    return (operationsById.get(operation) || {}).speedup_reference || null;
  }

  function speedupReferenceName(referenceId) {
    if (referenceId === "upstream-parpar") return "upstream ParPar";
    return (implementationsById.get(referenceId) || {}).name || referenceId || "reference";
  }

  function speedupRows(operation) {
    const referenceId = speedupReferenceId(operation);
    const rows = [];
    if (!referenceId) return rows;
    for (const system of benchmarkData.systems) {
      const result = resultFor(system.id, operation);
      if (!result) continue;
      const parparRs = result.measurements["parpar-rs"];
      const reference = result.measurements[referenceId];
      const ratio = parparRs && reference ? reference.wall / parparRs.wall : null;
      if (ratio !== null && Number.isFinite(ratio)) rows.push({ system, result, ratio });
    }
    rows.sort((a, b) => b.ratio - a.ratio);
    return rows;
  }

  function renderSpeedup() {
    const chart = document.getElementById("speedup-chart");
    const note = document.getElementById("speedup-note");
    const notes = document.getElementById("speedup-notes");
    clear(chart);
    clear(notes);
    note.textContent = "";

    const operation = state.speedupOperation;
    const rows = speedupRows(operation);
    const referenceName = speedupReferenceName(speedupReferenceId(operation));
    if (!rows.length) {
      chart.appendChild(emptyState(`No paired parpar-rs/${referenceName} measurements for this operation.`));
      return;
    }

    const scale = tickScale(Math.max(...rows.map((row) => row.ratio), 1));
    const rowHeight = 27;
    const margin = { top: 12, right: 72, bottom: 42, left: 178 };
    const plotWidth = CHART_WIDTH - margin.left - margin.right;
    const plotHeight = rows.length * rowHeight;
    const height = margin.top + plotHeight + margin.bottom;
    const operationName = (operationsById.get(operation) || {}).name || operation;
    const svg = makeSvg(CHART_WIDTH, height, `${operationName} speedup over ${referenceName}`);
    addXAxis(svg, scale, margin.left, margin.top, plotWidth, plotHeight);

    rows.forEach(({ system, ratio }, index) => {
      const y = margin.top + index * rowHeight + 4;
      const width = (ratio / scale.top) * plotWidth;
      svg.appendChild(svgEl("text", {
        x: margin.left - 10,
        y: y + 13,
        "text-anchor": "end",
      }, system.result_name));
      const rect = svgEl("rect", {
        x: margin.left,
        y,
        width,
        height: rowHeight - 9,
        fill: ratio >= 1 ? SPEEDUP_POSITIVE : SPEEDUP_NEGATIVE,
      });
      rect.appendChild(svgEl("title", {}, `${system.result_name}: ${fmtSpeedup(ratio)}`));
      svg.appendChild(rect);
      svg.appendChild(svgEl("text", {
        x: margin.left + width + 7,
        y: y + 13,
      }, fmtSpeedup(ratio)));
    });

    if (scale.top > 1) {
      const parityX = margin.left + (1 / scale.top) * plotWidth;
      svg.appendChild(svgEl("line", {
        class: "axis-line",
        x1: parityX,
        x2: parityX,
        y1: margin.top,
        y2: margin.top + plotHeight,
      }));
      svg.appendChild(svgEl("text", {
        x: parityX,
        y: margin.top + plotHeight + 34,
        "text-anchor": "middle",
      }, "parity"));
    }

    chart.appendChild(svg);
    note.textContent = `${rows.length} systems shown versus ${referenceName}, sorted by wall-clock ratio.`;
    appendMeasurementNotes(notes, rows);
  }

  function appendObjectTable(container, columns, rows) {
    clear(container);
    const table = el("table");
    const thead = el("thead");
    const headRow = el("tr");
    for (const column of columns) headRow.appendChild(el("th", "", column.label));
    thead.appendChild(headRow);
    table.appendChild(thead);
    const tbody = el("tbody");
    for (const row of rows) {
      const tr = el("tr");
      for (const column of columns) {
        const value = typeof column.value === "function" ? column.value(row) : row[column.key];
        tr.appendChild(el("td", column.className || "", value === undefined || value === null || value === "" ? "-" : String(value)));
      }
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    container.appendChild(table);
  }

  function renderSystems() {
    appendObjectTable(document.getElementById("system-table"), [
      { key: "result_name", label: "system" },
      { key: "arch", label: "arch" },
      { key: "cpu", label: "CPU" },
      { key: "cores", label: "cores" },
      { key: "isa", label: "relevant ISA" },
      { key: "kernel", label: "kernel" },
      { key: "upstream_parpar_version", label: "ParPar ref" },
      { label: "dataset", value: (system) => datasetLongLabel(system) },
    ], benchmarkData.systems);
  }

  function renderSpecialTables() {
    appendObjectTable(document.getElementById("adaptive-table"), [
      { key: "effective_memory", label: "effective memory" },
      { key: "strip_positions", label: "strip positions" },
      { key: "logical_input_traffic", label: "logical input traffic" },
      { key: "solver_memory_print", label: "solver memory print" },
      { key: "estimated_process_peak", label: "estimated process peak" },
    ], benchmarkData.adaptive_memory || []);

    appendObjectTable(document.getElementById("onepass-table"), [
      { key: "implementation", label: "implementation" },
      { key: "input_passes", label: "input passes" },
      { label: "wall", value: (row) => `${fmtWall(row.wall_seconds)} s` },
      { label: "cpu", value: (row) => `${fmtCpu(row.cpu_seconds)} cpu-s` },
      { label: "sys", value: (row) => `${fmtCpu(row.sys_seconds)} s` },
      { key: "solver_memory", label: "solver memory" },
      { key: "peak_rss", label: "peak RSS" },
    ], benchmarkData.one_pass_ceiling || []);
  }

  function renderMeta() {
    const meta = document.getElementById("run-meta");
    const parts = [
      `${benchmarkData.results.length} results`,
      `${benchmarkData.systems.length} systems`,
      `data updated ${benchmarkData.updated || "unknown"}`,
    ];
    if (publishData && publishData.run && publishData.run.sha && publishData.run.sha !== "unknown") {
      parts.push(`published from ${publishData.run.sha.slice(0, 8)}`);
    }
    meta.textContent = parts.join(" - ");
  }

  function initialiseControls() {
    const comparisonSelect = document.getElementById("comparison-operation");
    fillSelect(comparisonSelect, operationEntries(), state.comparisonOperation);
    comparisonSelect.addEventListener("change", () => {
      state.comparisonOperation = comparisonSelect.value;
      renderComparison();
    });

    const metricSelect = document.getElementById("comparison-metric");
    metricSelect.value = state.comparisonMetric;
    metricSelect.addEventListener("change", () => {
      state.comparisonMetric = metricSelect.value;
      renderComparison();
    });

    const speedupSelect = document.getElementById("speedup-operation");
    const speedupEntries = operationEntries()
      .filter(([operation]) => speedupRows(operation).length);
    fillSelect(speedupSelect, speedupEntries, state.speedupOperation);
    speedupSelect.addEventListener("change", () => {
      state.speedupOperation = speedupSelect.value;
      renderSpeedup();
    });
  }

  function buildIndexes() {
    systemsById = new Map(benchmarkData.systems.map((system) => [system.id, system]));
    operationsById = new Map(benchmarkData.operations.map((operation) => [operation.id, operation]));
    implementationsById = new Map(benchmarkData.implementations.map((implementation) => [implementation.id, implementation]));
    datasetsById = new Map(benchmarkData.datasets.map((dataset) => [dataset.id, dataset]));
    resultIndex = new Map(benchmarkData.results.map((result) => [`${result.system}|${result.operation}`, result]));
  }

  function validateShape() {
    for (const key of ["systems", "operations", "implementations", "datasets", "results"]) {
      if (!Array.isArray(benchmarkData[key])) throw new Error(`benchmark data missing ${key}`);
    }
  }

  function init() {
    Promise.all([
      fetchJson("data/benchmarks.json"),
      fetchJson("data/publish.json", true),
    ]).then(([data, publish]) => {
      benchmarkData = data;
      publishData = publish;
      validateShape();
      buildIndexes();
      initialiseControls();
      renderMeta();
      renderComparison();
      renderSpeedup();
      renderSystems();
      renderSpecialTables();
    }).catch((error) => {
      const meta = document.getElementById("run-meta");
      meta.textContent = `Could not load benchmark data: ${error.message}`;
      document.getElementById("comparison-chart").appendChild(emptyState("Benchmark data could not be loaded."));
    });
  }

  init();
})();
