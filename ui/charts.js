(() => {
  const palette = ["#8FABD4", "#5B91A3", "#DCE4EE"];
  let sequence = 0;

  function formatValue(value, unit = "") {
    const number = Number(value) || 0;
    const shown = number >= 100 ? Math.round(number).toString() : number.toFixed(number < 10 ? 1 : 0);
    return unit ? `${shown} ${unit}` : shown;
  }

  function lineChart(input, options = {}) {
    const width = 760;
    const height = 250;
    const pad = { top: 18, right: 20, bottom: 32, left: 54 };
    const plotWidth = width - pad.left - pad.right;
    const plotHeight = height - pad.top - pad.bottom;
    const raw = Array.isArray(input) ? input.slice(-24) : [];
    const values = raw.length ? raw.map((item) => Math.max(0, Number(item.value) || 0)) : Array(18).fill(0);
    const max = Math.max(1, ...values) * (values.every((value) => value === 0) ? 1 : 1.18);
    const baseline = pad.top + plotHeight;
    const x = (index) => pad.left + (values.length <= 1 ? 0 : index * plotWidth / (values.length - 1));
    const emptyBaseline = values.every((value) => value === 0);
    const y = (value) => emptyBaseline ? baseline - 1.4 : pad.top + plotHeight - Math.max(0, value) / max * plotHeight;
    const points = values.map((value, index) => [x(index), y(value)]);
    const path = points.map((point, index) => {
      if (index === 0) return `M ${point[0].toFixed(2)} ${point[1].toFixed(2)}`;
      const previous = points[index - 1];
      const control = (point[0] - previous[0]) * 0.42;
      return `C ${(previous[0] + control).toFixed(2)} ${previous[1].toFixed(2)}, ${(point[0] - control).toFixed(2)} ${point[1].toFixed(2)}, ${point[0].toFixed(2)} ${point[1].toFixed(2)}`;
    }).join(" ");
    const unit = options.unit || "ms";
    const grid = Array.from({ length: 5 }, (_, index) => {
      const gy = pad.top + index * plotHeight / 4;
      const value = max * (1 - index / 4);
      return `<g><line x1="${pad.left}" y1="${gy}" x2="${width - pad.right}" y2="${gy}" class="chart-grid-line"/><text x="${pad.left - 10}" y="${gy + 4}" text-anchor="end" class="chart-axis-label">${formatValue(value, unit)}</text></g>`;
    }).join("");
    const xLabels = ["60m", "45m", "30m", "15m", "now"].map((label, index) => {
      const lx = pad.left + index * plotWidth / 4;
      return `<text x="${lx}" y="${height - 7}" text-anchor="${index === 0 ? "start" : index === 4 ? "end" : "middle"}" class="chart-axis-label">${label}</text>`;
    }).join("");
    return `<svg class="line-chart" viewBox="0 0 ${width} ${height}" role="img" aria-label="${options.label || "Telemetry line chart"}" preserveAspectRatio="none">
      ${grid}<line x1="${pad.left}" y1="${baseline}" x2="${width - pad.right}" y2="${baseline}" class="chart-zero-axis"/>
      <path d="${path}" class="chart-series"/>
      ${points.length && values.some((value) => value > 0) ? `<circle cx="${points[points.length - 1][0]}" cy="${points[points.length - 1][1]}" r="3.4" class="chart-point"/>` : ""}
      ${xLabels}
    </svg>`;
  }

  function donutChart(entries, options = {}) {
    const values = (Array.isArray(entries) ? entries : []).map((entry) => ({
      label: String(entry.label || "Other"),
      value: Math.max(0, Number(entry.value) || 0),
      color: entry.color || palette[0],
    }));
    const total = values.reduce((sum, entry) => sum + entry.value, 0);
    const radius = 61;
    const circumference = 2 * Math.PI * radius;
    let offset = 0;
    const segments = total > 0 ? values.filter((entry) => entry.value > 0).map((entry) => {
      const length = entry.value / total * circumference;
      const segment = `<circle cx="100" cy="100" r="${radius}" fill="none" stroke="${entry.color}" stroke-width="15" stroke-dasharray="${Math.max(0, length - 1.5)} ${circumference}" stroke-dashoffset="${-offset}" transform="rotate(-90 100 100)" class="donut-segment"/>`;
      offset += length;
      return segment;
    }).join("") : `<circle cx="100" cy="100" r="${radius}" fill="none" stroke="#5B91A3" stroke-width="15"/>`;
    const center = options.center === undefined ? total : options.center;
    const legend = values.map((entry) => {
      const percent = total > 0 ? Math.round(entry.value / total * 100) : 0;
      return `<div class="donut-legend-item"><span class="legend-swatch" style="--swatch:${entry.color}"></span><span class="legend-name">${escapeHtml(entry.label)}</span><span class="legend-value">${entry.value}</span><span class="legend-percent">${percent}%</span></div>`;
    }).join("");
    return `<div class="donut-wrap"><svg class="donut-chart" viewBox="0 0 200 200" role="img" aria-label="${options.label || "Breakdown chart"}">
      <circle cx="100" cy="100" r="${radius}" fill="none" stroke="#5B91A3" stroke-width="15"/>
      ${segments}<text x="100" y="96" text-anchor="middle" class="donut-center-value">${escapeHtml(String(center))}</text>
      <text x="100" y="118" text-anchor="middle" class="donut-center-label">${escapeHtml(options.centerLabel || "TOTAL")}</text>
    </svg><div class="donut-legend">${legend}</div></div>`;
  }

  function escapeHtml(value) {
    return String(value).replace(/[&<>"']/g, (character) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[character]);
  }

  window.AscensionCharts = { lineChart, donutChart, palette };
})();
