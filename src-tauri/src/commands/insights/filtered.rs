//! Only model aggregates may leave the view. No prompts, account or task titles.
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, sync::Arc};

#[derive(Serialize, Deserialize)]
pub(crate) struct ModelRow {
    pool: String,
    model: String,
    records: u64,
    input: u64,
    cached: Option<u64>,
    output: u64,
    reasoning: Option<u64>,
    reasoning_records: u64,
    api_usd: Option<f64>,
    unpriced: u64,
    credits: Option<f64>,
}

fn quote(s: &str) -> String {
    let prefix = if s.trim_start().starts_with(['=', '+', '-', '@']) {
        "'"
    } else {
        ""
    };
    format!(
        "\"{prefix}{}\"",
        s.replace('"', "\"\"").replace(['\r', '\n', '\t'], " ")
    )
}

fn csv(window: &str, rows: &[ModelRow]) -> String {
    let mut text = String::from("\u{feff}window,pool,model,records,input,cached,output,reasoning,reasoning_records,api_usd,unpriced,credits\r\n");
    for r in rows {
        let cols = [
            quote(window),
            quote(&r.pool),
            quote(&r.model),
            r.records.to_string(),
            r.input.to_string(),
            r.cached.map(|x| x.to_string()).unwrap_or_default(),
            r.output.to_string(),
            r.reasoning.map(|x| x.to_string()).unwrap_or_default(),
            r.reasoning_records.to_string(),
            r.api_usd.map(|x| x.to_string()).unwrap_or_default(),
            r.unpriced.to_string(),
            r.credits.map(|x| x.to_string()).unwrap_or_default(),
        ];
        text.push_str(&cols.join(","));
        text.push_str("\r\n");
    }
    text
}

#[tauri::command]
pub(crate) fn export_filtered_models(
    state: tauri::State<'_, Arc<crate::AppState>>,
    period: String,
    format: String,
    rows: Vec<ModelRow>,
) -> Result<String, String> {
    if rows.is_empty() {
        return Err("当前筛选没有模型记录".into());
    }
    let now = chrono::Local::now();
    let content = match format.as_str() {
        "csv" => csv(&period, &rows),
        "json" => serde_json::to_string_pretty(&serde_json::json!({
            "exported_at":now.to_rfc3339(),"window":period,"models":rows
        }))
        .map_err(|e| e.to_string())?,
        _ => return Err("不支持的导出格式".into()),
    };
    let dir = state.data_dir.join("exports");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!(
        "models_{}.{format}",
        now.format("%Y%m%d_%H%M%S_%f")
    ));
    let mut out = fs::File::create_new(&file).map_err(|e| e.to_string())?;
    out.write_all(content.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(file.to_string_lossy().into_owned())
}

#[test]
fn csv_sanitizes_external_model_names() {
    assert_eq!(quote(" \t=4+5"), "\"'  =4+5\"");
    assert_eq!(quote("a,\"b\""), "\"a,\"\"b\"\"\"");
}
