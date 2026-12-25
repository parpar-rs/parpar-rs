"""Shared loading, validation and Markdown rendering for benchmarks.json."""

import json
import re
from pathlib import Path

SECTION_OPERATIONS = {
    "creation": ["create-multi", "create-single"],
    "verification": ["verify-multi", "verify-single"],
    "repair": ["repair-corrupt"],
    "scan": ["scan-misalign"],
}
DATASET_TABLE_SUFFIXES = {
    "atom-200m": "200 MiB",
    "legacy-256m": "256 MiB",
    "kirkwood-16m": "16 MiB",
}


def load_data(path):
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    validate(data)
    return data


def by_id(items):
    return {item["id"]: item for item in items}


def fmt_num(value):
    if value is None:
        return ""
    value = float(value)
    if value.is_integer():
        return str(int(value))
    return f"{value:.2f}".rstrip("0").rstrip(".")


def fmt_wall(value):
    return f"{float(value):.2f}"


def fmt_speedup(value):
    value = float(value)
    if value >= 10:
        return f"{value:.1f}".rstrip("0").rstrip(".") + "x"
    return f"{value:.2f}".rstrip("0").rstrip(".") + "x"


def escape_cell(value):
    return str(value).replace("|", "\\|")


def validate(data):
    if data.get("schema") != 1:
        raise ValueError("benchmarks.json schema must be 1")
    if not isinstance(data.get("updated"), str) or not data["updated"]:
        raise ValueError("benchmarks.json missing updated date")

    required_lists = (
        "implementations", "operations", "datasets", "systems", "results",
        "adaptive_memory", "one_pass_ceiling",
    )
    for key in required_lists:
        if not isinstance(data.get(key), list):
            raise ValueError(f"benchmarks.json missing list: {key}")

    for key in ("implementations", "operations", "datasets", "systems"):
        seen = set()
        for item in data[key]:
            item_id = item.get("id")
            if not item_id:
                raise ValueError(f"{key} entry missing id")
            if item_id in seen:
                raise ValueError(f"duplicate {key} id: {item_id}")
            seen.add(item_id)

    implementations = by_id(data["implementations"])
    operations = by_id(data["operations"])
    datasets = by_id(data["datasets"])
    systems = by_id(data["systems"])

    for operation in data["operations"]:
        if operation.get("section") not in SECTION_OPERATIONS:
            raise ValueError(f"unknown operation section: {operation.get('id')}")
        if operation["id"] not in SECTION_OPERATIONS[operation["section"]]:
            raise ValueError(f"operation not in its section: {operation['id']}")
        if operation.get("speedup_reference") not in implementations:
            raise ValueError(f"unknown speedup reference for operation: {operation['id']}")

    for system in data["systems"]:
        if system.get("dataset") not in datasets:
            raise ValueError(f"unknown dataset for system {system['id']}: {system.get('dataset')}")
        for key in ("name", "result_name", "arch", "cpu", "cores", "isa", "kernel"):
            if not system.get(key):
                raise ValueError(f"system {system['id']} missing {key}")

    seen_rows = set()
    for row in data["results"]:
        system = row.get("system")
        operation = row.get("operation")
        if system not in systems:
            raise ValueError(f"result references unknown system: {system}")
        if operation not in operations:
            raise ValueError(f"result references unknown operation: {operation}")
        key = (system, operation)
        if key in seen_rows:
            raise ValueError(f"duplicate result row: {system}/{operation}")
        seen_rows.add(key)
        measurements = row.get("measurements")
        if not isinstance(measurements, dict) or not measurements:
            raise ValueError(f"result has no measurements: {system}/{operation}")
        for implementation, values in measurements.items():
            if implementation not in implementations:
                raise ValueError(f"unknown implementation {implementation} in {system}/{operation}")
            wall = values.get("wall")
            if not isinstance(wall, (int, float)) or wall <= 0:
                raise ValueError(f"invalid wall time for {system}/{operation}/{implementation}")
            cpu = values.get("cpu")
            if cpu is not None and (not isinstance(cpu, (int, float)) or cpu <= 0):
                raise ValueError(f"invalid cpu time for {system}/{operation}/{implementation}")
        best = row.get("best", [])
        if not isinstance(best, list) or any(item not in measurements for item in best):
            raise ValueError(f"invalid best marker for {system}/{operation}")
        if "notes" in row and not isinstance(row["notes"], str):
            raise ValueError(f"invalid notes for {system}/{operation}")

    for row in data.get("adaptive_memory", []):
        for key in ("effective_memory", "strip_positions", "logical_input_traffic",
                    "solver_memory_print", "estimated_process_peak"):
            if key not in row:
                raise ValueError(f"adaptive_memory row missing {key}")
    for row in data.get("one_pass_ceiling", []):
        for key in ("implementation", "input_passes", "wall_seconds", "cpu_seconds",
                    "sys_seconds", "solver_memory", "peak_rss"):
            if key not in row:
                raise ValueError(f"one_pass_ceiling row missing {key}")


def measurement_cell(values, is_best):
    if not values:
        return "-"
    wall = f"{fmt_wall(values['wall'])} s"
    if is_best:
        wall = f"**{wall}**"
    if "cpu" in values:
        wall += f" ({fmt_num(values['cpu'])} cpu-s)"
    return wall


def result_index(data):
    return {(row["system"], row["operation"]): row for row in data["results"]}


def dataset_suffix(system):
    suffix = DATASET_TABLE_SUFFIXES.get(system.get("dataset"))
    return f" ({suffix})" if suffix else ""


def system_heading(system):
    return f"**{system['result_name']}**{dataset_suffix(system)}"


def comparison_table(data, section, implementations):
    index = result_index(data)
    impl_names = by_id(data["implementations"])
    header = "| workload | " + " | ".join(impl_names[item]["name"] for item in implementations) + " |"
    lines = [header, "| --- | " + " | ".join("---" for _ in implementations) + " |"]
    operation_ids = SECTION_OPERATIONS[section]
    operations = by_id(data["operations"])
    for system in data["systems"]:
        rows = [(op, index.get((system["id"], op))) for op in operation_ids]
        rows = [(op, row) for op, row in rows if row]
        if not rows:
            continue
        lines.append(f"| {system_heading(system)} |" + " |" * len(implementations))
        for operation_id, row in rows:
            cells = [operations[operation_id]["short_name"]]
            for implementation in implementations:
                cells.append(measurement_cell(
                    row["measurements"].get(implementation),
                    implementation in row.get("best", []),
                ))
            lines.append("| " + " | ".join(cells) + " |")
    return "\n".join(lines)


def flat_system_label(system, row):
    details = []
    suffix = DATASET_TABLE_SUFFIXES.get(system.get("dataset"))
    if suffix:
        details.append(suffix)
    if row.get("note"):
        details.append(row["note"])
    if details:
        return f"{system['result_name']} ({', '.join(details)})"
    return system["result_name"]


def speedup_cell(row):
    parpar_rs = row["measurements"].get("parpar-rs")
    turbo = row["measurements"].get("par2cmdline-turbo")
    if not parpar_rs or not turbo:
        return "-"
    ratio = turbo["wall"] / parpar_rs["wall"]
    bold = "parpar-rs" in row.get("best", []) and ratio >= 1.05
    text = fmt_speedup(ratio)
    if bold:
        text = f"**{text}**"
    return text


def grouped_turbo_table(data, section, operation_order):
    index = result_index(data)
    operations = by_id(data["operations"])
    lines = [
        "| workload | parpar-rs | par2cmdline-turbo | speedup |",
        "| --- | --- | --- | --- |",
    ]
    for system in data["systems"]:
        rows = [(op, index.get((system["id"], op))) for op in operation_order]
        rows = [(op, row) for op, row in rows if row]
        if not rows:
            continue
        lines.append(f"| {system_heading(system)} | | | |")
        for operation_id, row in rows:
            cells = [operations[operation_id]["short_name"]]
            for implementation in ("parpar-rs", "par2cmdline-turbo"):
                cells.append(measurement_cell(
                    row["measurements"].get(implementation),
                    implementation in row.get("best", []),
                ))
            cells.append(speedup_cell(row))
            lines.append("| " + " | ".join(cells) + " |")
    return "\n".join(lines)


def turbo_table(data, section):
    index = result_index(data)
    lines = [
        "| workload | parpar-rs | par2cmdline-turbo | speedup |",
        "| --- | --- | --- | --- |",
    ]
    for system in data["systems"]:
        operation = SECTION_OPERATIONS[section][0]
        row = index.get((system["id"], operation))
        if not row:
            continue
        cells = [flat_system_label(system, row)]
        for implementation in ("parpar-rs", "par2cmdline-turbo"):
            cells.append(measurement_cell(
                row["measurements"].get(implementation),
                implementation in row.get("best", []),
            ))
        cells.append(speedup_cell(row))
        lines.append("| " + " | ".join(cells) + " |")
    return "\n".join(lines)


def systems_table(data):
    lines = [
        "| system | arch | CPU | cores | relevant ISA | kernel selected | ParPar ref |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    for system in data["systems"]:
        lines.append("| " + " | ".join(escape_cell(value) for value in (
            system["name"], system["arch"], system["cpu"], system["cores"],
            system["isa"], system["kernel"], system.get("upstream_parpar_version") or "n/a",
        )) + " |")
    return "\n".join(lines)


def adaptive_memory_table(data):
    lines = [
        "| effective memory | strip positions | logical input traffic | solver memory print | estimated process peak |",
        "| --- | ---: | ---: | ---: | ---: |",
    ]
    for row in data["adaptive_memory"]:
        lines.append("| " + " | ".join(escape_cell(row[key]) for key in (
            "effective_memory", "strip_positions", "logical_input_traffic",
            "solver_memory_print", "estimated_process_peak",
        )) + " |")
    return "\n".join(lines)


def one_pass_ceiling_table(data):
    lines = [
        "| implementation | input passes | wall | cpu | sys | solver memory | peak RSS |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for row in data["one_pass_ceiling"]:
        lines.append("| " + " | ".join(escape_cell(value) for value in (
            row["implementation"],
            row["input_passes"],
            f"{fmt_wall(row['wall_seconds'])} s",
            f"{fmt_num(row['cpu_seconds'])} cpu-s",
            f"{fmt_num(row['sys_seconds'])} s",
            row["solver_memory"],
            row["peak_rss"],
        )) + " |")
    return "\n".join(lines)


def render_tables(data):
    return {
        "test-systems": systems_table(data),
        "creation": comparison_table(data, "creation", ["parpar-rs", "upstream-parpar", "par2cmdline-turbo"]),
        "verification": grouped_turbo_table(data, "verification", ["verify-single", "verify-multi"]),
        "repair": turbo_table(data, "repair"),
        "scan": turbo_table(data, "scan"),
        "adaptive-memory": adaptive_memory_table(data),
        "one-pass-ceiling": one_pass_ceiling_table(data),
    }


def render_template_text(template, data):
    tables = render_tables(data)

    def replace(match):
        name = match.group(1)
        if name not in tables:
            raise ValueError(f"unknown benchmark table directive: {name}")
        return tables[name]

    return re.sub(r"\{\{table:([a-z0-9-]+)\}\}", replace, template)


def render_template(template_path, output_path, data_path, check=False):
    data = load_data(data_path)
    template = Path(template_path).read_text(encoding="utf-8")
    rendered = render_template_text(template, data)
    output_path = Path(output_path)
    if check:
        current = output_path.read_text(encoding="utf-8") if output_path.exists() else ""
        if current != rendered:
            raise ValueError(f"{output_path} is not in sync with {data_path}; run scripts/render_benchmarks.py")
        return False
    output_path.write_text(rendered, encoding="utf-8")
    return True
