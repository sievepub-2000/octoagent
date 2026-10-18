//! The model vendors a profile can be set up for, with what each one needs filled in.
//!
//! One configuration shape covers them all: protocol, base URL, model, API key, plus the
//! [`crate::Endpoint`] extras (auth header, headers, query) for the vendors that differ. Picking
//! a vendor fills in everything but the key and the model; "Other" leaves the shape open for any
//! OpenAI-compatible service.

use crate::Provider;
use crate::catalog::LOCAL_PRESETS;

/// One vendor (or self-hosted runtime) and its defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct Vendor {
    /// Stable id, also stored as the profile's `preset` (it selects the dialect, see
    /// [`crate::Compat::for_provider`] and [`LOCAL_PRESETS`]).
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Wire protocol.
    pub protocol: Provider,
    /// Default base URL (`{…}` marks a part the user fills in).
    pub base_url: &'static str,
    /// Header carrying the key when it is not the protocol's own (see [`crate::Endpoint`]).
    pub auth_header: &'static str,
    /// Query parameters the vendor requires.
    pub query: &'static [(&'static str, &'static str)],
    /// Whether the vendor needs an API key.
    pub needs_key: bool,
    /// Runs on the user's own computer or network: reached directly, never through a proxy.
    pub local: bool,
    /// A model to start with (the user can pick another from the vendor's list).
    pub model_hint: &'static str,
}

const fn cloud(
    id: &'static str,
    name: &'static str,
    base_url: &'static str,
    model_hint: &'static str,
) -> Vendor {
    Vendor {
        id,
        name,
        protocol: Provider::OpenAiCompatible,
        base_url,
        auth_header: "",
        query: &[],
        needs_key: true,
        local: false,
        model_hint,
    }
}

/// Every vendor offered when adding a model, cloud services first, then self-hosted runtimes,
/// then "Other".
pub fn vendors() -> Vec<Vendor> {
    let mut v = vec![
        cloud("openai", "OpenAI", "https://api.openai.com/v1", "gpt-4.1"),
        Vendor {
            protocol: Provider::Anthropic,
            ..cloud(
                "anthropic",
                "Anthropic",
                "https://api.anthropic.com/v1",
                "claude-sonnet-4-5",
            )
        },
        Vendor {
            protocol: Provider::Gemini,
            ..cloud(
                "google",
                "Google Gemini",
                "https://generativelanguage.googleapis.com/v1beta",
                "gemini-2.5-flash",
            )
        },
        Vendor {
            auth_header: "api-key",
            query: &[("api-version", "2024-10-21")],
            ..cloud(
                "azure",
                "Azure OpenAI",
                "https://{resource}.openai.azure.com/openai/deployments/{deployment}",
                "{deployment}",
            )
        },
        cloud(
            "deepseek",
            "DeepSeek",
            "https://api.deepseek.com/v1",
            "deepseek-chat",
        ),
        cloud(
            "zhipuai",
            "智谱 GLM",
            "https://open.bigmodel.cn/api/paas/v4",
            "glm-4.6",
        ),
        cloud(
            "moonshotai-cn",
            "Moonshot Kimi",
            "https://api.moonshot.cn/v1",
            "kimi-k2-0905-preview",
        ),
        cloud(
            "alibaba-cn",
            "阿里云百炼 通义千问",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            "qwen-plus",
        ),
        cloud(
            "volcengine",
            "火山方舟 豆包",
            "https://ark.cn-beijing.volces.com/api/v3",
            "{endpoint-id}",
        ),
        cloud(
            "siliconflow-cn",
            "硅基流动",
            "https://api.siliconflow.cn/v1",
            "deepseek-ai/DeepSeek-V3",
        ),
        cloud(
            "baidu",
            "百度千帆",
            "https://qianfan.baidubce.com/v2",
            "ernie-4.5-turbo-128k",
        ),
        cloud(
            "tencent",
            "腾讯混元",
            "https://api.hunyuan.cloud.tencent.com/v1",
            "hunyuan-turbos-latest",
        ),
        cloud(
            "minimax-cn",
            "MiniMax",
            "https://api.minimaxi.com/v1",
            "MiniMax-M2",
        ),
        cloud("stepfun", "阶跃星辰", "https://api.stepfun.com/v1", "step-2-16k"),
        cloud("xai", "xAI Grok", "https://api.x.ai/v1", "grok-4"),
        cloud(
            "mistral",
            "Mistral",
            "https://api.mistral.ai/v1",
            "mistral-large-latest",
        ),
        cloud(
            "groq",
            "Groq",
            "https://api.groq.com/openai/v1",
            "llama-3.3-70b-versatile",
        ),
        cloud(
            "openrouter",
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            "openrouter/auto",
        ),
        cloud(
            "togetherai",
            "Together AI",
            "https://api.together.xyz/v1",
            "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        ),
        cloud(
            "fireworks-ai",
            "Fireworks AI",
            "https://api.fireworks.ai/inference/v1",
            "accounts/fireworks/models/llama-v3p3-70b-instruct",
        ),
    ];
    v.extend(LOCAL_PRESETS.iter().map(|p| Vendor {
        id: p.id,
        name: p.name,
        protocol: Provider::OpenAiCompatible,
        base_url: p.base_url,
        auth_header: "",
        query: &[],
        // Local servers take any key or none; ds-free-api wants the one made in its admin page.
        needs_key: p.id == "deepseek-web",
        local: true,
        model_hint: if p.id == "deepseek-web" {
            "deepseek-default"
        } else {
            crate::AUTO_MODEL
        },
    }));
    v.push(Vendor {
        needs_key: false,
        model_hint: crate::AUTO_MODEL,
        ..cloud(OTHER, "Other (OpenAI-compatible)", "", "")
    });
    v
}

/// Id of the open "any OpenAI-compatible service" entry.
pub const OTHER: &str = "";

/// The vendor a profile was set up for (by its `preset`); unknown ids are "Other".
pub fn vendor_of(preset: &str) -> Vendor {
    let all = vendors();
    let other = all.iter().position(|v| v.id == OTHER).unwrap_or(all.len() - 1);
    all.iter().find(|v| v.id == preset).unwrap_or(&all[other]).clone()
}

/// The settings protocol for a wire protocol.
pub fn provider_kind(p: &Provider) -> oa_core::settings::ProviderKind {
    use oa_core::settings::ProviderKind;
    match p {
        Provider::OpenAiCompatible => ProviderKind::OpenAiCompatible,
        Provider::Anthropic => ProviderKind::Anthropic,
        Provider::Gemini => ProviderKind::Gemini,
        Provider::OpenAiResponses => ProviderKind::OpenAiResponses,
    }
}

/// Lines of `name<sep>value` (headers `Name: value`, query `name=value`) as a map; blank lines and
/// lines without a name are skipped, spaces around both parts trimmed.
pub fn parse_pairs(text: &str, sep: char) -> std::collections::BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(sep)?;
            let k = k.trim();
            (!k.is_empty()).then(|| (k.to_owned(), v.trim().to_owned()))
        })
        .collect()
}

/// The map back as lines for the editor (`sep` between name and value).
pub fn format_pairs(map: &std::collections::BTreeMap<String, String>, sep: &str) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}{sep}{v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A new profile for `vendor`, with what the user typed (an empty model means "auto").
pub fn profile_for(
    vendor: &Vendor,
    id: &str,
    name: &str,
    base_url: &str,
    model: &str,
) -> oa_core::settings::LlmProfile {
    use oa_core::settings::{LlmProfile, ThinkingSetting};
    let model = model.trim();
    LlmProfile {
        id: id.to_owned(),
        name: name.trim().to_owned(),
        provider: provider_kind(&vendor.protocol),
        base_url: base_url.trim().trim_end_matches('/').to_owned(),
        model: if model.is_empty() {
            crate::AUTO_MODEL.to_owned()
        } else {
            model.to_owned()
        },
        preset: vendor.id.to_owned(),
        // A local runtime left to itself writes its chain of thought into the answer.
        thinking: if vendor.local {
            ThinkingSetting::Off
        } else {
            ThinkingSetting::Default
        },
        auth_header: vendor.auth_header.to_owned(),
        query: vendor
            .query
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        context_tokens: 131_072,
        ..LlmProfile::default()
    }
}

/// A profile id not in `taken`, from the vendor id.
pub fn new_profile_id(vendor: &Vendor, taken: &[&str]) -> String {
    let stem = if vendor.id.is_empty() { "custom" } else { vendor.id };
    (1..)
        .map(|n| {
            if n == 1 {
                stem.to_owned()
            } else {
                format!("{stem}-{n}")
            }
        })
        .find(|id| !taken.contains(&id.as_str()))
        .unwrap_or_else(|| stem.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_vendor_is_complete_and_listed_once() {
        let all = vendors();
        assert!(all.len() >= 25, "{}", all.len());
        let mut ids: Vec<&str> = all.iter().map(|v| v.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all.len(), "duplicate vendor id");
        for v in &all {
            if v.id == OTHER {
                continue;
            }
            assert!(!v.name.is_empty(), "{}", v.id);
            assert!(v.base_url.starts_with("http"), "{}: {}", v.id, v.base_url);
            assert!(!v.base_url.ends_with('/'), "{}: trailing slash", v.id);
            if v.local {
                assert!(!v.needs_key || v.id == "deepseek-web", "{}", v.id);
            } else {
                assert!(v.base_url.starts_with("https://"), "{}", v.id);
                assert!(v.needs_key, "{}", v.id);
            }
        }
        assert_eq!(all.last().map(|v| v.id), Some(OTHER), "Other comes last");
    }

    #[test]
    fn azure_sends_its_own_key_header_and_api_version() {
        let azure = vendor_of("azure");
        assert_eq!(azure.auth_header, "api-key");
        assert!(azure.query.iter().any(|(k, _)| *k == "api-version"));
        assert_eq!(vendor_of("google").protocol, Provider::Gemini);
        assert_eq!(vendor_of("anthropic").protocol, Provider::Anthropic);
    }

    #[test]
    fn unknown_presets_are_other_and_local_runtimes_are_local() {
        assert_eq!(vendor_of("no-such").id, OTHER);
        assert!(vendor_of("vllm").local);
        assert!(vendor_of("ollama").local);
        assert_eq!(vendor_of("vllm").model_hint, crate::AUTO_MODEL);
    }

    #[test]
    fn the_endpoint_swaps_the_key_header_and_adds_headers_and_query() {
        use crate::Endpoint;
        let bearer = [
            ("authorization", "Bearer k".to_owned()),
            ("accept", "x".to_owned()),
        ];
        // Nothing set: the protocol's own headers.
        let plain = Endpoint::default().apply(&bearer, Some("k"));
        assert_eq!(plain[0], ("authorization".to_owned(), "Bearer k".to_owned()));
        // Azure: the bare key in `api-key`, no Authorization header.
        let azure = Endpoint {
            auth_header: "api-key".into(),
            headers: vec![("X-Team".into(), "a".into()), ("Accept".into(), "y".into())],
            query: vec![("api-version".into(), "2024-10-21".into())],
        };
        let h = azure.apply(&bearer, Some("k"));
        assert!(!h.iter().any(|(n, _)| n == "authorization"), "{h:?}");
        assert!(h.contains(&("api-key".to_owned(), "k".to_owned())));
        assert!(h.contains(&("X-Team".to_owned(), "a".to_owned())));
        assert!(
            h.contains(&("Accept".to_owned(), "y".to_owned())),
            "extra headers win"
        );
        assert!(!h.contains(&("accept".to_owned(), "x".to_owned())));
        assert_eq!(
            azure.url_with_query("https://r.openai.azure.com/openai/deployments/d/chat/completions"),
            "https://r.openai.azure.com/openai/deployments/d/chat/completions?api-version=2024-10-21"
        );
        assert_eq!(
            azure.url_with_query("https://g/v1beta/models/m:streamGenerateContent?alt=sse"),
            "https://g/v1beta/models/m:streamGenerateContent?alt=sse&api-version=2024-10-21"
        );
        // A custom `Authorization` keeps the Bearer form.
        let auth = Endpoint {
            auth_header: "Authorization".into(),
            ..Endpoint::default()
        };
        let x = [("x-api-key", "k".to_owned())];
        assert_eq!(
            auth.apply(&x, Some("k")),
            [("authorization".to_owned(), "Bearer k".to_owned())]
        );
        assert!(crate::is_auto_model("auto") && crate::is_auto_model(" ") && !crate::is_auto_model("glm53"));
    }

    #[test]
    fn editor_lines_round_trip_and_new_profiles_take_the_vendor_defaults() {
        let h = parse_pairs(
            "X-Team: office\n\n: no name\nBroken line\n Accept : text/plain ",
            ':',
        );
        assert_eq!(h.len(), 2);
        assert_eq!(h["Accept"], "text/plain");
        assert_eq!(parse_pairs(&format_pairs(&h, ": "), ':'), h);
        let q = parse_pairs("api-version=2024-10-21", '=');
        assert_eq!(format_pairs(&q, "="), "api-version=2024-10-21");

        let azure = vendor_of("azure");
        let p = profile_for(
            &azure,
            "azure",
            " Work ",
            "https://r.openai.azure.com/openai/deployments/d/",
            "",
        );
        assert_eq!(p.model, crate::AUTO_MODEL);
        assert_eq!(p.base_url, "https://r.openai.azure.com/openai/deployments/d");
        assert_eq!(p.auth_header, "api-key");
        assert_eq!(p.query["api-version"], "2024-10-21");
        assert_eq!(p.name, "Work");
        let local = profile_for(
            &vendor_of("vllm"),
            "vllm",
            "4号机",
            "http://2.2.2.2:8000/v1",
            "glm53",
        );
        assert_eq!(local.thinking, oa_core::settings::ThinkingSetting::Off);
        assert_eq!(local.preset, "vllm");
        assert_eq!(new_profile_id(&vendor_of("vllm"), &["vllm", "vllm-2"]), "vllm-3");
        assert_eq!(new_profile_id(&vendor_of(""), &[]), "custom");
    }
}
