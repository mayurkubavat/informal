//! SDC 2.1 line tokenizer and recursive command parser.

use super::{
    ClockGroupKind, SdcCaseAnalysis, SdcClock, SdcClockGroup, SdcGeneratedClock, SdcIoDelay,
    SdcModeConstraints, SdcTimingException, TimingExceptionKind, DEFAULT_SDC_MODE,
};

/// Joins backslash-continued lines while preserving the starting 1-based line number.
fn logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut start_line = 0usize;
    for (idx, raw) in text.lines().enumerate() {
        let lineno = idx + 1;
        let trimmed = raw.trim();
        if cur.is_empty() {
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            start_line = lineno;
        }
        if let Some(prefix) = trimmed.strip_suffix('\\') {
            cur.push_str(prefix);
            cur.push(' ');
        } else {
            cur.push_str(trimmed);
            out.push((start_line, std::mem::take(&mut cur)));
        }
    }
    if !cur.trim().is_empty() {
        out.push((start_line, cur));
    }
    out
}

/// Splits one SDC Tcl command into words, preserving `{...}`, `"..."`, and `[...]`.
fn split_sdc_words(line: &str) -> Vec<String> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'#' || bytes[i] == b';' {
            if i < bytes.len() && bytes[i] == b';' {
                i += 1;
                continue;
            }
            break;
        }
        let mut word = String::new();
        let mut brace_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut in_quote = false;
        while i < bytes.len() {
            let ch = bytes[i] as char;
            if in_quote {
                if ch == '\\' && i + 1 < bytes.len() {
                    i += 1;
                    word.push(bytes[i] as char);
                } else if ch == '"' {
                    in_quote = false;
                } else {
                    word.push(ch);
                }
                i += 1;
                continue;
            }
            match ch {
                '"' if brace_depth == 0 && bracket_depth == 0 => {
                    in_quote = true;
                }
                '{' => {
                    if brace_depth > 0 || bracket_depth > 0 {
                        word.push(ch);
                    }
                    brace_depth += 1;
                }
                '}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    if brace_depth > 0 || bracket_depth > 0 {
                        word.push(ch);
                    }
                }
                '[' => {
                    bracket_depth += 1;
                    word.push(ch);
                }
                ']' => {
                    bracket_depth = bracket_depth.saturating_sub(1);
                    word.push(ch);
                }
                c if c.is_ascii_whitespace() && brace_depth == 0 && bracket_depth == 0 => {
                    break;
                }
                ';' if brace_depth == 0 && bracket_depth == 0 => {
                    break;
                }
                _ => word.push(ch),
            }
            i += 1;
        }
        if !word.is_empty() {
            out.push(word);
        }
    }
    out
}

/// Extracts target object names from an SDC object specification such as
/// `[get_ports {clk}]`, `[get_clocks {c1 c2}]`, `[get_pins u/q]`, `{a b}`, or `clk`.
fn extract_sdc_targets(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let words = split_sdc_words(inner.trim());
        if words.is_empty() {
            return Vec::new();
        }
        let cmd = words[0].as_str();
        if matches!(cmd, "all_inputs" | "all_outputs" | "all_registers") {
            return vec![format!("[{cmd}]")];
        }
        // `get_ports`, `get_pins`, `get_clocks`, `get_cells`, `get_nets`: skip flags, return args.
        let mut out = Vec::new();
        let mut idx = 1;
        while idx < words.len() {
            let w = &words[idx];
            if w.starts_with('-') {
                // Skip option (and its value for `-of_objects` / `-filter` / `-hierarchical`)
                if matches!(w.as_str(), "-of_objects" | "-of" | "-filter") {
                    idx += 2;
                } else {
                    idx += 1;
                }
                continue;
            }
            for part in w.split_whitespace() {
                let clean = part.trim_matches(['{', '}', '"']);
                if !clean.is_empty() {
                    out.push(clean.to_string());
                }
            }
            idx += 1;
        }
        return out;
    }
    trimmed
        .split_whitespace()
        .map(|p| p.trim_matches(['{', '}', '"']).to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Parses an SDC 2.1 string into [`SdcModeConstraints`] tagged with `mode` and provenance `source_file`.
pub fn parse_sdc_str(
    text: &str,
    mode: &str,
    source_file: Option<&str>,
) -> Result<SdcModeConstraints, String> {
    let mode_norm = if mode.trim().is_empty() {
        DEFAULT_SDC_MODE.to_string()
    } else {
        mode.trim().to_ascii_lowercase()
    };
    let mut mc = SdcModeConstraints {
        mode: mode_norm.clone(),
        ..Default::default()
    };
    if let Some(sf) = source_file {
        mc.files.push(sf.to_string());
    }
    let src_opt = source_file.map(str::to_string);

    for (line, stmt) in logical_lines(text) {
        let words = split_sdc_words(&stmt);
        let Some(cmd) = words.first().map(String::as_str) else {
            continue;
        };
        match cmd {
            "set_sdc_version" | "set_units" | "current_design" => {
                // Standard SDC metadata directives.
            }
            "create_clock" => {
                let mut name: Option<String> = None;
                let mut period: Option<f64> = None;
                let mut waveform: Option<(f64, f64)> = None;
                let mut add = false;
                let mut targets = Vec::new();
                let mut i = 1;
                while i < words.len() {
                    match words[i].as_str() {
                        "-name" => {
                            i += 1;
                            name = words.get(i).cloned();
                        }
                        "-period" => {
                            i += 1;
                            let p = words.get(i).ok_or_else(|| {
                                format!("SDC:{line}: create_clock missing -period value")
                            })?;
                            period = Some(
                                p.parse::<f64>()
                                    .map_err(|_| format!("SDC:{line}: invalid -period `{p}`"))?,
                            );
                        }
                        "-waveform" => {
                            i += 1;
                            let wf = words.get(i).ok_or_else(|| {
                                format!("SDC:{line}: create_clock missing -waveform value")
                            })?;
                            let nums: Vec<f64> = wf
                                .split_whitespace()
                                .map(|n| n.parse::<f64>())
                                .collect::<Result<_, _>>()
                                .map_err(|_| format!("SDC:{line}: invalid -waveform `{wf}`"))?;
                            if nums.len() != 2 {
                                return Err(format!(
                                    "SDC:{line}: -waveform expects 2 edges, got `{wf}`"
                                ));
                            }
                            waveform = Some((nums[0], nums[1]));
                        }
                        "-add" => add = true,
                        "-comment" => {
                            i += 1;
                        }
                        other if other.starts_with('-') => {
                            return Err(format!(
                                "SDC:{line}: unsupported create_clock option `{other}`"
                            ));
                        }
                        other => targets.extend(extract_sdc_targets(other)),
                    }
                    i += 1;
                }
                let period_ns =
                    period.ok_or_else(|| format!("SDC:{line}: create_clock requires -period"))?;
                if !period_ns.is_finite() || period_ns <= 0.0 {
                    return Err(format!("SDC:{line}: -period must be positive"));
                }
                let wf = waveform.unwrap_or((0.0, period_ns / 2.0));
                let cname = name
                    .or_else(|| targets.first().cloned())
                    .ok_or_else(|| format!("SDC:{line}: create_clock requires -name or target"))?;
                mc.clocks.push(SdcClock {
                    name: cname,
                    period_ns,
                    waveform: wf,
                    targets,
                    add,
                    mode: mode_norm.clone(),
                    source_file: src_opt.clone(),
                    line,
                });
            }
            "create_generated_clock" => {
                let mut name: Option<String> = None;
                let mut source_pin: Option<String> = None;
                let mut master_clock: Option<String> = None;
                let mut divide_by: Option<u32> = None;
                let mut multiply_by: Option<u32> = None;
                let mut invert = false;
                let mut targets = Vec::new();
                let mut i = 1;
                while i < words.len() {
                    match words[i].as_str() {
                        "-name" => {
                            i += 1;
                            name = words.get(i).cloned();
                        }
                        "-source" => {
                            i += 1;
                            if let Some(raw) = words.get(i) {
                                source_pin = extract_sdc_targets(raw).into_iter().next();
                            }
                        }
                        "-master_clock" => {
                            i += 1;
                            master_clock = words.get(i).cloned();
                        }
                        "-divide_by" => {
                            i += 1;
                            let v = words.get(i).ok_or_else(|| {
                                format!("SDC:{line}: create_generated_clock missing -divide_by")
                            })?;
                            divide_by =
                                Some(v.parse::<u32>().map_err(|_| {
                                    format!("SDC:{line}: invalid -divide_by `{v}`")
                                })?);
                        }
                        "-multiply_by" => {
                            i += 1;
                            let v = words.get(i).ok_or_else(|| {
                                format!("SDC:{line}: create_generated_clock missing -multiply_by")
                            })?;
                            multiply_by =
                                Some(v.parse::<u32>().map_err(|_| {
                                    format!("SDC:{line}: invalid -multiply_by `{v}`")
                                })?);
                        }
                        "-invert" => invert = true,
                        "-combinational" | "-add" => {}
                        "-edges" | "-edge_shift" | "-duty_cycle" | "-comment" => {
                            i += 1;
                        }
                        other if other.starts_with('-') => {
                            return Err(format!(
                                "SDC:{line}: unsupported create_generated_clock option `{other}`"
                            ));
                        }
                        other => targets.extend(extract_sdc_targets(other)),
                    }
                    i += 1;
                }
                let src = source_pin.ok_or_else(|| {
                    format!("SDC:{line}: create_generated_clock requires -source")
                })?;
                let cname = name.or_else(|| targets.first().cloned()).ok_or_else(|| {
                    format!("SDC:{line}: create_generated_clock requires -name or target")
                })?;
                mc.generated_clocks.push(SdcGeneratedClock {
                    name: cname,
                    source_pin: src,
                    master_clock,
                    divide_by,
                    multiply_by,
                    invert,
                    targets,
                    mode: mode_norm.clone(),
                    source_file: src_opt.clone(),
                    line,
                });
            }
            "set_clock_groups" => {
                let mut relation: Option<ClockGroupKind> = None;
                let mut groups: Vec<Vec<String>> = Vec::new();
                let mut i = 1;
                while i < words.len() {
                    match words[i].as_str() {
                        "-asynchronous" => relation = Some(ClockGroupKind::Asynchronous),
                        "-logically_exclusive" => {
                            relation = Some(ClockGroupKind::LogicallyExclusive)
                        }
                        "-physically_exclusive" => {
                            relation = Some(ClockGroupKind::PhysicallyExclusive)
                        }
                        "-group" => {
                            i += 1;
                            let g = words.get(i).ok_or_else(|| {
                                format!("SDC:{line}: set_clock_groups missing -group list")
                            })?;
                            groups.push(extract_sdc_targets(g));
                        }
                        "-name" | "-comment" => {
                            i += 1;
                        }
                        "-allow_paths" => {}
                        other => {
                            return Err(format!(
                                "SDC:{line}: unsupported set_clock_groups option `{other}`"
                            ));
                        }
                    }
                    i += 1;
                }
                let rel = relation.ok_or_else(|| {
                    format!("SDC:{line}: set_clock_groups requires -asynchronous|-logically_exclusive|-physically_exclusive")
                })?;
                if groups.is_empty() {
                    return Err(format!("SDC:{line}: set_clock_groups requires -group"));
                }
                mc.clock_groups.push(SdcClockGroup {
                    relation: rel,
                    groups,
                    mode: mode_norm.clone(),
                    source_file: src_opt.clone(),
                    line,
                });
            }
            "set_input_delay" | "set_output_delay" => {
                let is_input = cmd == "set_input_delay";
                let mut clock: Option<String> = None;
                let mut delay_ns: Option<f64> = None;
                let mut max = false;
                let mut min = false;
                let mut targets = Vec::new();
                let mut i = 1;
                while i < words.len() {
                    match words[i].as_str() {
                        "-clock" => {
                            i += 1;
                            if let Some(raw) = words.get(i) {
                                clock = extract_sdc_targets(raw).into_iter().next();
                            }
                        }
                        "-max" => max = true,
                        "-min" => min = true,
                        "-clock_fall"
                        | "-add_delay"
                        | "-rise"
                        | "-fall"
                        | "-network_latency_included"
                        | "-source_latency_included" => {}
                        "-reference_pin" => {
                            i += 1;
                        }
                        other if other.starts_with('-') && other.parse::<f64>().is_err() => {
                            return Err(format!("SDC:{line}: unsupported {cmd} option `{other}`"));
                        }
                        other => {
                            if delay_ns.is_none() {
                                if let Ok(v) = other.parse::<f64>() {
                                    delay_ns = Some(v);
                                    i += 1;
                                    continue;
                                }
                            }
                            targets.extend(extract_sdc_targets(other));
                        }
                    }
                    i += 1;
                }
                let clk = clock.ok_or_else(|| format!("SDC:{line}: {cmd} requires -clock"))?;
                let val =
                    delay_ns.ok_or_else(|| format!("SDC:{line}: {cmd} requires delay value"))?;
                if !max && !min {
                    max = true;
                    min = true;
                }
                mc.io_delays.push(SdcIoDelay {
                    is_input,
                    clock: clk,
                    delay_ns: val,
                    max,
                    min,
                    targets,
                    mode: mode_norm.clone(),
                    source_file: src_opt.clone(),
                    line,
                });
            }
            "set_false_path" => {
                let mut from = Vec::new();
                let mut through = Vec::new();
                let mut to = Vec::new();
                let mut i = 1;
                while i < words.len() {
                    match words[i].as_str() {
                        "-from" | "-rise_from" | "-fall_from" => {
                            i += 1;
                            if let Some(raw) = words.get(i) {
                                from.extend(extract_sdc_targets(raw));
                            }
                        }
                        "-through" | "-rise_through" | "-fall_through" => {
                            i += 1;
                            if let Some(raw) = words.get(i) {
                                through.extend(extract_sdc_targets(raw));
                            }
                        }
                        "-to" | "-rise_to" | "-fall_to" => {
                            i += 1;
                            if let Some(raw) = words.get(i) {
                                to.extend(extract_sdc_targets(raw));
                            }
                        }
                        "-setup" | "-hold" | "-rise" | "-fall" | "-reset_path" => {}
                        "-comment" => {
                            i += 1;
                        }
                        other => {
                            return Err(format!(
                                "SDC:{line}: unsupported set_false_path option `{other}`"
                            ));
                        }
                    }
                    i += 1;
                }
                mc.exceptions.push(SdcTimingException {
                    kind: TimingExceptionKind::FalsePath,
                    from,
                    through,
                    to,
                    mode: mode_norm.clone(),
                    source_file: src_opt.clone(),
                    line,
                });
            }
            "set_multicycle_path" => {
                let mut cycles: Option<u32> = None;
                let mut setup = false;
                let mut hold = false;
                let mut start = false;
                let mut end = false;
                let mut from = Vec::new();
                let mut through = Vec::new();
                let mut to = Vec::new();
                let mut i = 1;
                while i < words.len() {
                    match words[i].as_str() {
                        "-setup" => setup = true,
                        "-hold" => hold = true,
                        "-start" => start = true,
                        "-end" => end = true,
                        "-from" | "-rise_from" | "-fall_from" => {
                            i += 1;
                            if let Some(raw) = words.get(i) {
                                from.extend(extract_sdc_targets(raw));
                            }
                        }
                        "-through" | "-rise_through" | "-fall_through" => {
                            i += 1;
                            if let Some(raw) = words.get(i) {
                                through.extend(extract_sdc_targets(raw));
                            }
                        }
                        "-to" | "-rise_to" | "-fall_to" => {
                            i += 1;
                            if let Some(raw) = words.get(i) {
                                to.extend(extract_sdc_targets(raw));
                            }
                        }
                        "-rise" | "-fall" | "-reset_path" => {}
                        "-comment" => {
                            i += 1;
                        }
                        other if other.starts_with('-') => {
                            return Err(format!(
                                "SDC:{line}: unsupported set_multicycle_path option `{other}`"
                            ));
                        }
                        other => {
                            cycles = Some(other.parse::<u32>().map_err(|_| {
                                format!("SDC:{line}: invalid multicycle multiplier `{other}`")
                            })?);
                        }
                    }
                    i += 1;
                }
                let cyc = cycles.ok_or_else(|| {
                    format!("SDC:{line}: set_multicycle_path requires path multiplier")
                })?;
                if !setup && !hold {
                    setup = true;
                }
                mc.exceptions.push(SdcTimingException {
                    kind: TimingExceptionKind::MulticyclePath {
                        cycles: cyc,
                        setup,
                        hold,
                        start,
                        end,
                    },
                    from,
                    through,
                    to,
                    mode: mode_norm.clone(),
                    source_file: src_opt.clone(),
                    line,
                });
            }
            "set_case_analysis" => {
                if words.len() < 3 {
                    return Err(format!(
                        "SDC:{line}: set_case_analysis requires `<0|1> <targets>`"
                    ));
                }
                let val: u8 = match words[1].to_ascii_lowercase().as_str() {
                    "0" | "zero" | "low" => 0,
                    "1" | "one" | "high" => 1,
                    other => {
                        return Err(format!(
                            "SDC:{line}: set_case_analysis value must be 0 or 1, got `{other}`"
                        ));
                    }
                };
                let mut targets = Vec::new();
                for w in &words[2..] {
                    targets.extend(extract_sdc_targets(w));
                }
                mc.case_analyses.push(SdcCaseAnalysis {
                    value: val,
                    targets,
                    mode: mode_norm.clone(),
                    source_file: src_opt.clone(),
                    line,
                });
            }
            other => {
                return Err(format!("SDC:{line}: unsupported SDC command `{other}`"));
            }
        }
    }
    Ok(mc)
}
