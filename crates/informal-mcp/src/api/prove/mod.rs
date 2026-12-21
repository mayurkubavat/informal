//! Formal property proving (`prove`, `prove_status`), scratch-task proposal
//! soundness validation (`proposal_validate`), and proposal lifecycle
//! management (`proposal_add`, `proposal_list`, `proposal_undo`, `decide`).

mod proposals;
mod validate;

use super::{counts, err, opt_f64, opt_str, prop_view, strings, Api, ApiError, Reply};
use informal_fpv::{Kind, Property};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// Parse a strictly positive finite timeout in seconds into a [`Duration`],
/// rejecting `NaN`, infinities, non-positive values, and overflow (`1e300`).
pub(super) fn parse_positive_duration(key: &str, secs: f64) -> Result<Duration, ApiError> {
    if !secs.is_finite() || secs <= 0.0 {
        return Err(err(
            "arguments",
            format!("{key} must be a finite number above 0"),
        ));
    }
    Duration::try_from_secs_f64(secs)
        .map_err(|_| err("arguments", format!("{key} is out of range")))
}

impl Api {
    pub(super) fn prove(&self, args: &Value) -> Reply {
        let names = strings(args, "properties")?;
        let task = opt_str(args, "task")?;
        let limit = match opt_f64(args, "time_limit_s")? {
            Some(t) => Some(parse_positive_duration("time_limit_s", t)?),
            None => None,
        };
        let max = self.opts.max_time;
        self.state.inner.lock().unwrap().progress = None;
        self.on_shell(true, move |sh| {
            let mut s = sh.session.borrow_mut();
            let task = match &task {
                Some(t) => Some(s.task_name(t).map_err(|e| err("not_found", e))?),
                None => None,
            };
            let mut which = Vec::new();
            for n in &names {
                let mut m = match &task {
                    Some(t) => {
                        let mut m = s.matching(&informal_fpv::session::qualify(t, n));
                        m.retain(|&i| &s.props[i].task == t);
                        m
                    }
                    None => Vec::new(),
                };
                if m.is_empty() {
                    m = s.matching(n);
                }
                if m.is_empty() {
                    return Err(err("not_found", format!("no property matches {n}")));
                }
                which.extend(m);
            }
            if let (Some(t), true) = (&task, names.is_empty()) {
                which = s
                    .props_of(t)
                    .into_iter()
                    .filter(|&i| s.props[i].enabled && s.props[i].kind != Kind::Assume)
                    .collect();
                if which.is_empty() {
                    return Err(err("rejected", format!("task {t} has nothing to prove")));
                }
            }
            which.sort();
            which.dedup();
            which.retain(|&i| s.props[i].kind != Kind::Assume);
            if !names.is_empty() && which.is_empty() {
                return Err(err(
                    "rejected",
                    "only assumptions were named: nothing to prove",
                ));
            }
            let old = s.time_limit;
            s.time_limit = limit.unwrap_or(old).min(max);
            s.stop.store(false, Ordering::SeqCst);
            let done = s.prove(&which);
            let used = s.time_limit;
            s.time_limit = old;
            let done = done.map_err(|e| err("rejected", format!("{e:#}")))?;
            let results: Vec<&Property> = done.iter().map(|&i| &s.props[i]).collect();
            Ok(json!({
                "schema": "informal.prove/1",
                "time_limit_s": used.as_secs_f64(),
                "stopped": s.stop.load(Ordering::SeqCst),
                "counts": counts(results.iter().copied()),
                "results": results.iter().map(|p| prove_view(p)).collect::<Vec<_>>(),
            }))
        })?
    }

    /// `prove` with `wait: false`: start it and return.
    pub(super) fn prove_start(self: &Arc<Self>, args: &Value) -> Reply {
        let long = self.begin_long()?;
        self.state.inner.lock().unwrap().last_prove = None;
        let (api, args) = (self.clone(), args.clone());
        std::thread::spawn(move || {
            let r = api.prove(&args);
            api.state.inner.lock().unwrap().last_prove = Some(r);
            drop(long);
            api.changed("prove");
        });
        Ok(json!({"schema": "informal.prove/1", "started": true}))
    }

    pub(super) fn prove_status(&self) -> Reply {
        let i = self.state.inner.lock().unwrap();
        let running = self.state.is_busy();
        let mut reply = json!({"schema": "informal.progress/1", "running": running});
        if let Some(p) = &i.progress {
            reply["total"] = json!(p.total);
            reply["done"] = json!(p.done);
            reply["elapsed_ms"] = json!(p.elapsed_ms as u64);
            reply["properties"] = p
                .props
                .iter()
                .map(|q| {
                    let mut v = json!({"name": q.name, "kind": q.kind, "status": q.status});
                    if let Some(e) = &q.engine {
                        v["engine"] = json!(e);
                    }
                    if let Some(d) = q.depth {
                        v["depth"] = json!(d);
                    }
                    if let Some(ms) = q.ms {
                        v["time_ms"] = json!(ms as u64);
                    }
                    v
                })
                .collect();
        }
        match &i.last_prove {
            Some(Ok(r)) if !running => reply["result"] = r.clone(),
            Some(Err(e)) if !running => {
                reply["error"] = json!({"code": e.code, "message": e.message})
            }
            _ => {}
        }
        Ok(reply)
    }
}

/// A property in a prove reply: without its text and source, which the
/// caller named it by.
fn prove_view(p: &Property) -> Value {
    let mut v = prop_view(p, false);
    if let Some(o) = v.as_object_mut() {
        o.remove("expr");
        o.remove("source");
        o.remove("enabled");
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{Mode, Options};

    #[test]
    fn parse_positive_duration_rejects_invalid_and_overflow_values() {
        for bad in [1e300, -1.0, 0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let e = parse_positive_duration("time_limit_s", bad)
                .expect_err(&format!("expected error for {bad}"));
            assert_eq!(e.code, "arguments");
        }
        assert_eq!(
            parse_positive_duration("time_limit_s", 2.5).unwrap(),
            Duration::from_millis(2500)
        );
    }

    #[test]
    fn prove_rejects_huge_and_negative_time_limit_without_panicking() {
        let dir =
            std::env::temp_dir().join(format!("informal-mcp-prove-dur-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let api = Arc::new(Api::spawn(
            Vec::new(),
            dir.join("work"),
            Options {
                mode: Mode::ReadOnly,
                root: dir.clone(),
                workdir: dir.join("work"),
                max_time: Duration::from_secs(30),
            },
        ));

        let huge = api
            .call("prove", &json!({"time_limit_s": 1e300}))
            .unwrap_err();
        assert_eq!(huge.code, "arguments");

        let neg = api
            .call("prove", &json!({"time_limit_s": -1.0}))
            .unwrap_err();
        assert_eq!(neg.code, "arguments");

        let zero = api
            .call("prove", &json!({"time_limit_s": 0.0}))
            .unwrap_err();
        assert_eq!(zero.code, "arguments");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
