use crate::api_client;
use crate::window_ops;
use crate::AppState;
use serde::Serialize;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DetailCard {
    pub(crate) title: String,
    pub(crate) pct: String,
    pub(crate) color: String,
    pub(crate) qty: String,
    pub(crate) reset: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DetailUsageRow {
    pub(crate) name: String,
    pub(crate) pct: f64,
    pub(crate) color: String,
    pub(crate) detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DetailModelItem {
    pub(crate) name: String,
    pub(crate) depth: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DetailModelGroup {
    pub(crate) group: String,
    pub(crate) locked: bool,
    pub(crate) items: Vec<DetailModelItem>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SourceDetail {
    pub(crate) source_id: String,
    pub(crate) head: String,
    pub(crate) dot_color: String,
    pub(crate) sub: String,
    pub(crate) cards: Vec<DetailCard>,
    pub(crate) usage_details: Vec<DetailUsageRow>,
    pub(crate) model_groups: Vec<DetailModelGroup>,
    #[serde(default)]
    pub(crate) enabled_sources: Vec<String>,
}

fn pct_color_hex(pct: Option<f64>, exhausted: bool) -> String {
    if exhausted {
        return "#FDA4AF".to_string();
    }
    match pct {
        Some(v) if v >= 90.0 => "#FF6B7A".to_string(),
        Some(v) if v >= 80.0 => "#FBBF24".to_string(),
        Some(_) => "#FFFFFF".to_string(),
        None => "#9CA3AF".to_string(),
    }
}

fn format_int_commas(n: i64) -> String {
    let neg = n < 0;
    let s = n.abs().to_string();
    let mut rev = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            rev.push(',');
        }
        rev.push(ch);
    }
    let out: String = rev.chars().rev().collect();
    if neg { format!("-{out}") } else { out }
}

fn fmt_credits(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    if let Ok(v) = t.parse::<f64>() {
        if v.is_finite() {
            let mut rounded = (v * 100.0).round() / 100.0;
            if rounded == 0.0 {
                rounded = 0.0;
            }
            if (rounded - rounded.round()).abs() < 1e-6 {
                return format_int_commas(rounded.round() as i64);
            }
            let fixed = format!("{rounded:.2}");
            if let Some((int_str, frac_str)) = fixed.split_once('.') {
                let frac = frac_str.trim_end_matches('0');
                let neg = rounded < 0.0 && int_str == "-0";
                let int_fmt = if neg {
                    "-0".to_string()
                } else {
                    format_int_commas(int_str.parse::<i64>().unwrap_or(0))
                };
                return if frac.is_empty() {
                    int_fmt
                } else {
                    format!("{int_fmt}.{frac}")
                };
            }
            return fixed;
        }
    }
    t.to_string()
}

fn format_reset_with_cd(ts_opt: Option<f64>, rst: &str, empty_fallback: &str) -> String {
    let trimmed = rst.trim();
    let now = api_client::now_unix_secs();
    if let Some(ts) = ts_opt {
        if ts > now {
            let cd = api_client::format_reset_countdown(Some(ts), trimmed);
            let label = if trimmed.is_empty() { "--" } else { trimmed };
            return format!("{label}（剩 {cd}）");
        }
    }
    if !trimmed.is_empty() && trimmed != "--" {
        format!("{trimmed} 重置")
    } else {
        empty_fallback.to_string()
    }
}

fn json_str_list(v: Option<&serde_json::Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(|s| s.to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_enabled_sources(state: &Arc<AppState>, source_id: &str) -> Vec<String> {
    let mut list: Vec<String> = if state.debug_mock_active.load(std::sync::atomic::Ordering::SeqCst) {
        ["ag_gem", "ag_cg", "codex", "gem", "studio", "wb"]
            .into_iter()
            .map(String::from)
            .collect()
    } else if let Ok(cfg) = state.config.lock() {
        let mut out: Vec<String> = crate::enabled_quota_ids(&cfg)
            .map(String::from)
            .collect();
        if cfg.show_workbuddy {
            out.push("wb".to_string());
        }
        out
    } else {
        Vec::new()
    };
    if !source_id.is_empty() && !list.iter().any(|s| s == source_id) {
        list.push(source_id.to_string());
    }
    list
}

fn workbuddy_detail(b: &crate::workbuddy_billing::WbBilling) -> SourceDetail {
    let mut detail = SourceDetail {
        source_id: "wb".into(),
        head: "WorkBuddy".into(),
        dot_color: "#2ED1B2".into(),
        sub: b.plan_name.clone(),
        cards: Vec::new(),
        usage_details: Vec::new(),
        model_groups: Vec::new(),
        enabled_sources: Vec::new(),
    };
    if !b.logged_in {
        detail.sub = "积分余额未同步，请在偏好设置中登录 WorkBuddy".into();
        return detail;
    }
    if b.error.is_some() {
        detail.sub = "同步失败，显示上次余额".into();
    }
    let next = b.nearest_expire_at.map(|ts| {
        let label = if b.nearest_is_reset { "下次刷新" } else { "最近到期" };
        format!("{} · {}", label, api_client::format_reset_countdown(Some(ts), "—"))
    }).unwrap_or_default();
    for (title, value, reset) in [
        ("剩余积分", b.remaining, next),
        ("已用积分", b.used, format!("总计 {} 积分", fmt_credits(&b.total.to_string()))),
    ] {
        detail.cards.push(DetailCard {
            title: title.into(),
            pct: fmt_credits(&value.to_string()),
            color: pct_color_hex(Some(0.0), false),
            qty: String::new(),
            reset,
        });
    }
    detail
}

pub(crate) fn build_source_detail(state: &Arc<AppState>, source_id: &str) -> SourceDetail {
    let mut detail = if source_id == "wb" {
        let billing = state.wb_billing.lock().unwrap_or_else(|err| err.into_inner());
        workbuddy_detail(&billing)
    } else {
        let cache = state
            .cache
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        match source_id {
        "codex" => {
            let c = &cache.codex;
            let cards = [(false, c.cur, c.cur_reset_ts), (true, c.wk, c.wk_reset_ts)]
                .into_iter()
                .filter_map(|(weekly, used, ts)| {
                    let v = used?;
                    Some(DetailCard {
                        title: format!("{} 已用", c.label(weekly)),
                        pct: format!("{v:.1}%"),
                        color: pct_color_hex(Some(v), v >= 100.0),
                        qty: format!("剩余 {:.1}%", 100.0 - v),
                        reset: format_reset_with_cd(ts, &c.reset(weekly), "暂无重置时间"),
                    })
                })
                .collect();
            let channels = state.last_channels.lock().map(|g| g.clone()).unwrap_or_default();
            let sub = if !channels.codex_err.is_empty() {
                channels.codex_err
            } else {
                format!("{} · {}", channels.codex, c.plan.to_uppercase())
            };
            SourceDetail {
                source_id: "codex".into(),
                head: "Codex".into(),
                dot_color: "#788493".into(),
                sub,
                cards,
                usage_details: Vec::new(),
                model_groups: Vec::new(),
                enabled_sources: Vec::new(),
            }
        }
        "gem" => {
            let cp = cache.current_pct;
            let wp = cache.weekly_pct;
            let c_rem = fmt_credits(&cache.current_remaining);
            let w_rem = fmt_credits(&cache.weekly_remaining);
            let c_rst = format_reset_with_cd(cache.current_reset_ts, &cache.current_reset, "-- 重置");
            let w_rst = format_reset_with_cd(cache.weekly_reset_ts, &cache.weekly_reset, "-- 重置");

            let gm = cache.gemini_models.as_ref();
            let mut depths = json_str_list(gm.and_then(|v| v.get("depths")));
            if depths.is_empty() {
                depths = vec!["低".to_string(), "中".to_string(), "高".to_string()];
            }
            let depths_str = depths.join("/");
            let mut chat_list = json_str_list(gm.and_then(|v| v.get("chat")));
            if chat_list.is_empty() {
                chat_list = vec![
                    "自动".to_string(),
                    "4 Hydrogen".to_string(),
                    "4 Neon".to_string(),
                    "4 Carbon".to_string(),
                ];
            }
            let task_list = json_str_list(gm.and_then(|v| v.get("task")));
            let task_depths = json_str_list(gm.and_then(|v| v.get("taskDepths")));
            let locked_list = json_str_list(gm.and_then(|v| v.get("locked")));
            let has_task = gm
                .and_then(|v| v.get("hasTask"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true);

            let mut mgroups = vec![DetailModelGroup {
                group: format!("对话模式（可选思考深度：{depths_str}）"),
                locked: false,
                items: chat_list
                    .into_iter()
                    .map(|m| {
                        let d = if m == "自动" || m.eq_ignore_ascii_case("Auto") {
                            "自适应".to_string()
                        } else {
                            depths_str.clone()
                        };
                        DetailModelItem { name: m, depth: d }
                    })
                    .collect(),
            }];

            if !task_list.is_empty() {
                let t_depths_str = task_depths.join("/");
                let t_title = if t_depths_str.is_empty() {
                    "任务模式".to_string()
                } else {
                    format!("任务模式（可选深度：{t_depths_str}）")
                };
                mgroups.push(DetailModelGroup {
                    group: t_title,
                    locked: false,
                    items: task_list
                        .into_iter()
                        .map(|m| {
                            let d = if m == "自动" || m.eq_ignore_ascii_case("Auto") {
                                "自适应".to_string()
                            } else if !t_depths_str.is_empty() {
                                t_depths_str.clone()
                            } else {
                                "可用".to_string()
                            };
                            DetailModelItem { name: m, depth: d }
                        })
                        .collect(),
                });
            } else if has_task {
                mgroups.push(DetailModelGroup {
                    group: "任务模式（暂无深度选择）".to_string(),
                    locked: false,
                    items: vec![DetailModelItem {
                        name: "任务模式".to_string(),
                        depth: "默认".to_string(),
                    }],
                });
            }

            if !locked_list.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: "未开放 / 需升级".to_string(),
                    locked: true,
                    items: locked_list
                        .into_iter()
                        .map(|m| DetailModelItem {
                            name: m,
                            depth: "需升级".to_string(),
                        })
                        .collect(),
                });
            }

            SourceDetail {
                source_id: "gem".to_string(),
                head: "Gemini".to_string(),
                dot_color: "#5B9BFF".to_string(),
                sub: String::new(),
                cards: vec![
                    DetailCard {
                        title: "5 小时已用".to_string(),
                        pct: cp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(cp, cp.is_some() && cache.current_exhausted),
                        qty: if c_rem.is_empty() {
                            String::new()
                        } else {
                            format!("剩余 {c_rem} Credits")
                        },
                        reset: c_rst,
                    },
                    DetailCard {
                        title: "每周已用".to_string(),
                        pct: wp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(wp, wp.is_some() && cache.weekly_exhausted),
                        qty: if w_rem.is_empty() {
                            String::new()
                        } else {
                            format!("剩余 {w_rem} Credits")
                        },
                        reset: w_rst,
                    },
                ],
                usage_details: Vec::new(),
                model_groups: mgroups,
                enabled_sources: Vec::new(),
            }
        }
        "ag_gem" => {
            let cp = cache.agy.gem_cur_pct;
            let wp = cache.agy.gem_wk_pct;
            let c_rst = format_reset_with_cd(
                cache.agy.gem_cur_reset_ts,
                &cache.agy.gem_cur_reset,
                "当前满额",
            );
            let w_rst = format_reset_with_cd(
                cache.agy.gem_wk_reset_ts,
                &cache.agy.gem_wk_reset,
                "当前满额",
            );

            let mut g4_items = Vec::new();
            let mut orch_items = Vec::new();
            for m in &cache.agy.gem_models {
                let name = m.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                if name.is_empty() {
                    continue;
                }
                let depth = json_str_list(m.get("depths")).join(" / ");
                if name.to_ascii_lowercase().contains("orchestrator") {
                    orch_items.push(DetailModelItem {
                        name: name.to_string(),
                        depth,
                    });
                } else {
                    g4_items.push(DetailModelItem {
                        name: name.replace("Gemini ", ""),
                        depth,
                    });
                }
            }
            let mut mgroups = Vec::new();
            if !g4_items.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: "Gemini 系列（可用 · 含思考深度）".to_string(),
                    locked: false,
                    items: g4_items,
                });
            }
            if !orch_items.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: "Orchestrator 系列（可用）".to_string(),
                    locked: false,
                    items: orch_items,
                });
            }
            if mgroups.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: "可用模型".to_string(),
                    locked: false,
                    items: vec![DetailModelItem {
                        name: "同步后自动解析".to_string(),
                        depth: String::new(),
                    }],
                });
            }

            SourceDetail {
                source_id: "ag_gem".to_string(),
                head: "Antigravity · Gemini".to_string(),
                dot_color: "#9D7BFF".to_string(),
                sub: String::new(),
                cards: vec![
                    DetailCard {
                        title: "5 小时已用".to_string(),
                        pct: cp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(cp, cp.is_some() && cache.agy.gem_cur_exhausted),
                        qty: String::new(),
                        reset: c_rst,
                    },
                    DetailCard {
                        title: "每周已用".to_string(),
                        pct: wp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(wp, wp.is_some() && cache.agy.gem_wk_exhausted),
                        qty: String::new(),
                        reset: w_rst,
                    },
                ],
                usage_details: Vec::new(),
                model_groups: mgroups,
                enabled_sources: Vec::new(),
            }
        }
        "ag_cg" => {
            let cp = cache.agy.cg_cur_pct;
            let wp = cache.agy.cg_wk_pct;
            let c_rst = format_reset_with_cd(
                cache.agy.cg_cur_reset_ts,
                &cache.agy.cg_cur_reset,
                "当前满额",
            );
            let w_rst = format_reset_with_cd(
                cache.agy.cg_wk_reset_ts,
                &cache.agy.cg_wk_reset,
                "当前满额",
            );

            let items: Vec<DetailModelItem> = cache
                .agy
                .cg_models
                .iter()
                .filter_map(|m| {
                    let name = m.get("name").and_then(|v| v.as_str())?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some(DetailModelItem {
                        name: name.to_string(),
                        depth: json_str_list(m.get("depths")).join(" / "),
                    })
                })
                .collect();

            let mgroups = vec![DetailModelGroup {
                group: "Claude 系列（可用 · 含思考深度）".to_string(),
                locked: false,
                items: if items.is_empty() {
                    vec![DetailModelItem {
                        name: "同步后自动解析".to_string(),
                        depth: String::new(),
                    }]
                } else {
                    items
                },
            }];

            SourceDetail {
                source_id: "ag_cg".to_string(),
                head: "Antigravity · Claude".to_string(),
                dot_color: "#F06A9E".to_string(),
                sub: String::new(),
                cards: vec![
                    DetailCard {
                        title: "5 小时已用".to_string(),
                        pct: cp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(cp, cp.is_some() && cache.agy.cg_cur_exhausted),
                        qty: String::new(),
                        reset: c_rst,
                    },
                    DetailCard {
                        title: "每周已用".to_string(),
                        pct: wp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(wp, wp.is_some() && cache.agy.cg_wk_exhausted),
                        qty: String::new(),
                        reset: w_rst,
                    },
                ],
                usage_details: Vec::new(),
                model_groups: mgroups,
                enabled_sources: Vec::new(),
            }
        }
        _ => {
            let st = &cache.studio;
            let tier = if st.tier.trim().is_empty() {
                "免费层级".to_string()
            } else {
                st.tier.trim().to_string()
            };
            let peak_pct = st.peak_pct;
            let (left_pct_str, left_col, left_qty, left_rst) = if let Some(top0) = st.top_usage.first() {
                let tname = top0.get("name").and_then(|v| v.as_str()).unwrap_or("模型");
                let mut tqty = top0.get("qty").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if tqty.is_empty() {
                    if let Some(rpd) = top0.get("rpdRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        tqty = format!("RPD {rpd}");
                    } else if let Some(tpm) = top0.get("tpmRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        tqty = format!("TPM {tpm}");
                    } else if let Some(rpm) = top0.get("rpmRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        tqty = format!("RPM {rpm}");
                    }
                }
                let pval = peak_pct.or_else(|| top0.get("pct").and_then(|v| v.as_f64())).unwrap_or(0.0);
                let qty = if tqty.is_empty() {
                    tname.to_string()
                } else {
                    format!("{tname} · {tqty}")
                };
                let rst = top0
                    .get("reset")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("太平洋时间 00:00 重置")
                    .to_string();
                (
                    format!("{pval:.1}%"),
                    pct_color_hex(Some(pval), st.peak_exhausted),
                    qty,
                    rst,
                )
            } else {
                (
                    peak_pct.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "0.0%".to_string()),
                    peak_pct
                        .map(|v| pct_color_hex(Some(v), st.peak_exhausted))
                        .unwrap_or_else(|| "#FFFFFF".to_string()),
                    "今日暂无 API 调用记录".to_string(),
                    "太平洋时间 00:00 重置".to_string(),
                )
            };

            let cards = vec![
                DetailCard {
                    title: "今日峰值用量".to_string(),
                    pct: left_pct_str,
                    color: left_col,
                    qty: left_qty,
                    reset: left_rst,
                },
                DetailCard {
                    title: "可用模型数".to_string(),
                    pct: format!("{} 可用", st.avail_count),
                    color: "#34C78A".to_string(),
                    qty: format!("{} 个当前层级未开放", st.locked_count),
                    reset: "按最新主力自动排序".to_string(),
                },
            ];

            let mut usage_details = Vec::new();
            for item in &st.top_usage {
                let mut parts = Vec::new();
                if let Some(rpd) = item.get("rpdRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    parts.push(format!("RPD {rpd}"));
                }
                if let Some(rpm) = item.get("rpmRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    parts.push(format!("RPM {rpm}"));
                }
                if let Some(tpm) = item.get("tpmRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    parts.push(format!("TPM {tpm}"));
                }
                if parts.is_empty() {
                    if let Some(q) = item.get("qty").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        parts.push(q.to_string());
                    }
                }
                let ipct = item.get("pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let iexh = item
                    .get("exhausted")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                usage_details.push(DetailUsageRow {
                    name: item.get("name").and_then(|v| v.as_str()).unwrap_or("模型").to_string(),
                    pct: ipct,
                    color: pct_color_hex(Some(ipct), iexh),
                    detail: if parts.is_empty() {
                        "已调用".to_string()
                    } else {
                        parts.join(" · ")
                    },
                });
            }

            let mut mgroups = Vec::new();
            let avail_items: Vec<DetailModelItem> = st
                .avail_models
                .iter()
                .filter_map(|m| {
                    let name = m.get("name").and_then(|v| v.as_str())?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let lim = m.get("limit").and_then(|v| v.as_str()).unwrap_or("");
                    Some(DetailModelItem {
                        name: name.to_string(),
                        depth: lim.to_string(),
                    })
                })
                .collect();
            if !avail_items.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: format!("最新主力可用（共 {} 个）", st.avail_count),
                    locked: false,
                    items: avail_items,
                });
            }
            let locked_items: Vec<DetailModelItem> = st
                .locked_models
                .iter()
                .filter_map(|m| {
                    let name = m.get("name").and_then(|v| v.as_str())?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some(DetailModelItem {
                        name: name.to_string(),
                        depth: "限额 0".to_string(),
                    })
                })
                .collect();
            if !locked_items.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: format!("当前层级未开放（共 {} 个）", st.locked_count),
                    locked: true,
                    items: locked_items,
                });
            }

            SourceDetail {
                source_id: "studio".to_string(),
                head: "AI Studio".to_string(),
                dot_color: "#34C78A".to_string(),
                sub: tier,
                cards,
                usage_details,
                model_groups: mgroups,
                enabled_sources: Vec::new(),
            }
        }
    }
    };
    detail.enabled_sources = resolve_enabled_sources(state, &detail.source_id);
    detail
}

#[tauri::command]
pub(crate) fn get_source_detail(
    state: tauri::State<'_, Arc<AppState>>,
    source_id: Option<String>,
) -> SourceDetail {
    let resolved = source_id
        .filter(|s| !s.trim().is_empty())
        .or_else(|| state.active_detail_source.lock().ok().and_then(|g| g.clone()))
        .unwrap_or_else(|| "gem".to_string());
    build_source_detail(&state, &resolved)
}

fn build_detail_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    let dw = 386.0_f64;
    let dh = 320.0_f64;
    let pos_opt = window_ops::compute_adjacent_window_pos(app, dw, dh);

    let mut builder = tauri::WebviewWindowBuilder::new(
        app,
        "detail",
        tauri::WebviewUrl::App("detail.html".into()),
    )
    .title("LiquidQuota · 来源详情")
    .inner_size(dw, dh)
    .resizable(false)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(false)
    .visible(false);

    if let Some((tx, ty)) = pos_opt {
        builder = builder.position(tx, ty);
    } else {
        builder = builder.center();
    }

    let win = builder
        .build()
        .map_err(|e| format!("创建详情窗口失败: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        let (mat, scheme, topmost) = window_ops::read_popup_style(app);
        window_ops::set_window_topmost(&win, topmost);
        window_ops::apply_window_material(&win, &mat, false, &scheme);
    }

    Ok(win)
}

#[tauri::command]
pub(crate) async fn toggle_source_detail(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    source_id: String,
) -> Result<(), String> {
    if !state.debug_mock_active.load(std::sync::atomic::Ordering::SeqCst)
        && !state.config.lock().is_ok_and(|cfg| crate::source_enabled(&cfg, &source_id))
    {
        return Ok(());
    }
    if let Some(win) = app.get_webview_window("detail") {
        let is_vis = win.is_visible().unwrap_or(false);
        let cur_active = state
            .active_detail_source
            .lock()
            .ok()
            .and_then(|g| g.clone());
        if cur_active.as_deref() == Some(source_id.as_str()) {
            return close_detail_window(app, state);
        }
        if let Ok(mut g) = state.active_detail_source.lock() {
            *g = Some(source_id.clone());
        }
        if is_vis {
            let w_hide = win.clone();
            let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
            let _ = app.run_on_main_thread(move || {
                window_ops::show_window_noactivate(&w_hide, false);
                let _ = done_tx.send(());
            });
            let _ = done_rx.recv();
        }
        window_ops::refresh_popup_window_geometry_and_style(&app, &win, 386.0, 320.0, false);
        let detail = build_source_detail(&state, &source_id);
        let _ = app.emit_to("detail", "detail-switch", &detail);
        return Ok(());
    }

    if let Ok(mut g) = state.active_detail_source.lock() {
        *g = Some(source_id);
    }
    if let Err(err) = build_detail_window(&app) {
        if let Ok(mut g) = state.active_detail_source.lock() {
            *g = None;
        }
        return Err(err);
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn switch_source_detail(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    source_id: String,
) -> Result<(), String> {
    let id = source_id.trim();
    if !matches!(id, "gem" | "ag_gem" | "ag_cg" | "studio" | "codex" | "wb") {
        return Ok(());
    }
    if !state.debug_mock_active.load(std::sync::atomic::Ordering::SeqCst)
        && !state.config.lock().is_ok_and(|cfg| crate::source_enabled(&cfg, id))
    {
        return Ok(());
    }
    let cur_active = state
        .active_detail_source
        .lock()
        .ok()
        .and_then(|g| g.clone());
    if cur_active.as_deref() == Some(id) {
        return Ok(());
    }
    if let Ok(mut g) = state.active_detail_source.lock() {
        *g = Some(id.to_string());
    }
    let detail = build_source_detail(&state, id);
    let _ = app.emit_to("detail", "detail-switch", &detail);
    Ok(())
}

#[tauri::command]
pub(crate) fn reveal_detail_window(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    source_id: String,
    height: f64,
    focus: Option<bool>,
) -> Result<(), String> {
    // A queued first paint must never reopen a cancelled or replaced selection.
    if !state.active_detail_source.lock().is_ok_and(|g| g.as_deref() == Some(source_id.as_str())) {
        return Ok(());
    }
    window_ops::reveal_popup_window(
        &app,
        "detail",
        386.0,
        180.0,
        500.0,
        height,
        focus.unwrap_or(false),
    )
}

#[tauri::command]
pub(crate) fn close_detail_window(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    window_ops::hide_popup_window(app, state, "detail".to_string())
}

#[cfg(test)]
mod tests {
    use super::fmt_credits;

    #[test]
    fn fmt_credits_rounds_and_formats_properly() {
        assert_eq!(fmt_credits("1000.0"), "1,000");
        assert_eq!(fmt_credits("922.870000003"), "922.87");
        assert_eq!(fmt_credits("77.129999969"), "77.13");
        assert_eq!(fmt_credits("1234.50"), "1,234.5");
        assert_eq!(fmt_credits("-0.001"), "0");
        assert_eq!(fmt_credits("0.0"), "0");
        assert_eq!(fmt_credits("-1234.56"), "-1,234.56");
        assert_eq!(fmt_credits("-0.25"), "-0.25");
        assert_eq!(fmt_credits("1000000"), "1,000,000");
        assert_eq!(fmt_credits(""), "");
        assert_eq!(fmt_credits("N/A"), "N/A");
    }
}
