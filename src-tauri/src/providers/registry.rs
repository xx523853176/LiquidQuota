//! 静态数据源元数据注册表（纯只读常量与白名单查询，不含任何计算或 IO 逻辑）。
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaPrimitive {
    RollingWindow,
    PeriodicPlan,
    CreditPool,
    UsageBalance,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ProviderDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub short_name: &'static str,
    pub order: u8,
    pub config_key: &'static str,
    pub channel_group: &'static str,
    pub quota_primitive: QuotaPrimitive,
    pub has_weekly_default: bool,
    pub has_insights: bool,
    pub has_forecast: bool,
    pub has_detail_sparkline: bool,
    pub has_model_groups: bool,
    pub supports_work_state: bool,
    pub supports_focus_window: bool,
    pub css_var: &'static str,
    pub default_currency: &'static str,
}

pub const PROVIDERS: &[ProviderDescriptor] = &[
    ProviderDescriptor {
        id: "gem",
        display_name: "Gemini Web",
        short_name: "Gemini",
        order: 1,
        config_key: "show_gemini_web",
        channel_group: "gem",
        quota_primitive: QuotaPrimitive::RollingWindow,
        has_weekly_default: true,
        has_insights: true,
        has_forecast: true,
        has_detail_sparkline: false,
        has_model_groups: false,
        supports_work_state: true,
        supports_focus_window: true,
        css_var: "--c-gem",
        default_currency: "USD",
    },
    ProviderDescriptor {
        id: "ag_gem",
        display_name: "AGY · Gemini",
        short_name: "AG·Gem",
        order: 2,
        config_key: "show_agy",
        channel_group: "agy",
        quota_primitive: QuotaPrimitive::RollingWindow,
        has_weekly_default: true,
        has_insights: true,
        has_forecast: true,
        has_detail_sparkline: false,
        has_model_groups: true,
        supports_work_state: true,
        supports_focus_window: true,
        css_var: "--c-aggem",
        default_currency: "USD",
    },
    ProviderDescriptor {
        id: "ag_cg",
        display_name: "AGY · Claude/GPT",
        short_name: "AG·CG",
        order: 3,
        config_key: "show_agy",
        channel_group: "agy",
        quota_primitive: QuotaPrimitive::RollingWindow,
        has_weekly_default: true,
        has_insights: true,
        has_forecast: true,
        has_detail_sparkline: false,
        has_model_groups: true,
        supports_work_state: true,
        supports_focus_window: true,
        css_var: "--c-agcg",
        default_currency: "USD",
    },
    ProviderDescriptor {
        id: "codex",
        display_name: "Codex",
        short_name: "Codex",
        order: 4,
        config_key: "show_codex",
        channel_group: "codex",
        quota_primitive: QuotaPrimitive::PeriodicPlan,
        has_weekly_default: true,
        has_insights: true,
        has_forecast: true,
        has_detail_sparkline: true,
        has_model_groups: false,
        supports_work_state: true,
        supports_focus_window: true,
        css_var: "--c-codex",
        default_currency: "USD",
    },
    ProviderDescriptor {
        id: "studio",
        display_name: "AI Studio",
        short_name: "Studio",
        order: 5,
        config_key: "show_ai_studio",
        channel_group: "studio",
        quota_primitive: QuotaPrimitive::CreditPool,
        has_weekly_default: false,
        has_insights: false,
        has_forecast: false,
        has_detail_sparkline: false,
        has_model_groups: false,
        supports_work_state: false,
        supports_focus_window: true,
        css_var: "--c-studio",
        default_currency: "USD",
    },
    ProviderDescriptor {
        id: "wb",
        display_name: "WorkBuddy",
        short_name: "WB",
        order: 6,
        config_key: "show_workbuddy",
        channel_group: "wb",
        quota_primitive: QuotaPrimitive::UsageBalance,
        has_weekly_default: false,
        has_insights: true,
        has_forecast: true,
        has_detail_sparkline: false,
        has_model_groups: true,
        supports_work_state: true,
        supports_focus_window: true,
        css_var: "--c-wb",
        default_currency: "CNY",
    },
];

pub fn all() -> &'static [ProviderDescriptor] {
    PROVIDERS
}

pub fn find(id: &str) -> Option<&'static ProviderDescriptor> {
    PROVIDERS.iter().find(|p| p.id == id)
}

pub fn is_valid_source(id: &str) -> bool {
    find(id).is_some()
}

pub fn is_valid_insights_pool(id: &str) -> bool {
    find(id).is_some_and(|p| p.has_insights)
}

pub fn quota_source_ids() -> impl Iterator<Item = &'static str> {
    PROVIDERS
        .iter()
        .filter(|p| p.id != "wb")
        .map(|p| p.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn registry_invariants_and_json_contract() {
        let items = all();
        assert_eq!(items.len(), 6);

        let mut seen = HashSet::new();
        let mut prev_order = 0u8;
        for p in items {
            assert!(seen.insert(p.id), "duplicate provider id: {}", p.id);
            assert!(p.order > prev_order, "order not strictly increasing at {}", p.id);
            prev_order = p.order;
            assert!(!p.display_name.is_empty());
            assert!(!p.short_name.is_empty());
            assert!(!p.config_key.is_empty());
            assert!(!p.channel_group.is_empty());
            assert!(p.css_var.starts_with("--c-"));
        }

        for id in ["gem", "ag_gem", "ag_cg", "codex", "studio", "wb"] {
            assert!(is_valid_source(id), "expected valid source: {id}");
        }
        assert!(!is_valid_source("unknown"));

        for id in ["gem", "ag_gem", "ag_cg", "codex", "wb"] {
            assert!(is_valid_insights_pool(id), "expected insights pool: {id}");
        }
        assert!(!is_valid_insights_pool("studio"));
        assert!(!is_valid_insights_pool("unknown"));

        let quota_ids: Vec<&str> = quota_source_ids().collect();
        assert_eq!(quota_ids, vec!["gem", "ag_gem", "ag_cg", "codex", "studio"]);

        let json_val = serde_json::to_value(items).expect("serialize registry");
        let arr = json_val.as_array().expect("json array");
        assert_eq!(arr.len(), 6);
        let first = arr[0].as_object().expect("json object");
        for field in [
            "id",
            "display_name",
            "short_name",
            "order",
            "config_key",
            "channel_group",
            "quota_primitive",
            "has_weekly_default",
            "has_insights",
            "has_forecast",
            "has_detail_sparkline",
            "has_model_groups",
            "supports_work_state",
            "supports_focus_window",
            "css_var",
            "default_currency",
        ] {
            assert!(first.contains_key(field), "missing serialized field: {field}");
        }
    }
}
