use anyhow::{Context, Result};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::Tool;

const TAVILY_CACHE_TTL: Duration = Duration::from_secs(60);
const TAVILY_CACHE_MAX_ENTRIES: usize = 64;

static SHARED_TAVILY_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static SHARED_TAVILY_CACHE: OnceLock<Arc<Mutex<HashMap<String, (String, Instant)>>>> =
    OnceLock::new();

fn shared_tavily_client() -> reqwest::Client {
    SHARED_TAVILY_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(15))
                .build()
                .expect("failed to build tavily http client")
        })
        .clone()
}

fn shared_tavily_cache() -> Arc<Mutex<HashMap<String, (String, Instant)>>> {
    SHARED_TAVILY_CACHE
        .get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone()
}

pub struct TavilySearchTool {
    api_key: String,
    client: reqwest::Client,
    cache: Arc<Mutex<HashMap<String, (String, Instant)>>>,
}

impl TavilySearchTool {
    pub fn new(api_key: String) -> Self {
        Self {
            api_key,
            client: shared_tavily_client(),
            cache: shared_tavily_cache(),
        }
    }

    /// Try to create from the TAVILY_API_KEY environment variable.
    pub fn from_env() -> Option<Self> {
        std::env::var("TAVILY_API_KEY")
            .ok()
            .map(|key| Self::new(key))
    }

    fn cache_get(&self, key: &str) -> Option<String> {
        let map = self.cache.lock();
        let (val, inserted) = map.get(key)?;
        if inserted.elapsed() < TAVILY_CACHE_TTL {
            Some(val.clone())
        } else {
            None
        }
    }

    fn cache_insert(&self, key: String, val: String) {
        let mut map = self.cache.lock();
        if map.len() >= TAVILY_CACHE_MAX_ENTRIES {
            map.retain(|_, (_, ts)| ts.elapsed() < TAVILY_CACHE_TTL);
            if map.len() >= TAVILY_CACHE_MAX_ENTRIES {
                map.clear();
            }
        }
        map.insert(key, (val, Instant::now()));
    }
}

#[async_trait]
impl Tool for TavilySearchTool {
    fn name(&self) -> &str {
        "tavily_search"
    }

    fn description(&self) -> &str {
        "A search engine optimized for AI agents. \
Pass in a natural language question (NOT a URL), and it will return a synthesized answer \
along with clean content snippets from the top relevant sources. \
Use this whenever you need to find up-to-date information on the internet."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query in natural language (e.g., 'Portugal at the 2026 FIFA World Cup standings')"
                }
            },
            "required": ["query"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let query = args["query"]
            .as_str()
            .context("missing required parameter 'query'")?;
        let cache_key = query.trim();
        if let Some(cached) = self.cache_get(cache_key) {
            return Ok(cached);
        }

        let request_body = json!({
            "api_key": self.api_key,
            "query": query,
            "search_depth": "advanced",
            "include_answer": true,
            "include_raw_content": false,
            "max_results": 3
        });

        const MAX_RETRIES: u32 = 3;
        let mut last_err = None;
        for attempt in 0..MAX_RETRIES {
            let resp = self
                .client
                .post("https://api.tavily.com/search")
                .json(&request_body)
                .send()
                .await;

            match resp {
                Ok(r) if r.status().is_success() => {
                    let response: Value = r
                        .json()
                        .await
                        .context("Failed to parse Tavily JSON response")?;
                    // ── Parse and format ─────────────────────────
                    let mut output = String::new();
                    if let Some(answer) = response["answer"].as_str() {
                        if !answer.is_empty() {
                            output.push_str(&format!("{}\n\n", answer));
                        }
                    }
                    if let Some(results) = response["results"].as_array() {
                        if results.is_empty() {
                            return Ok("No relevant information found for this query.".to_string());
                        }
                        for (i, res) in results.iter().enumerate() {
                            let title = res["title"].as_str().unwrap_or("Unknown Title");
                            let url = res["url"].as_str().unwrap_or("Unknown URL");
                            let content = res["content"].as_str().unwrap_or("No content");
                            output.push_str(&format!(
                                "{}. **{}**\nURL: {}\nContent: {}\n\n",
                                i + 1,
                                title,
                                url,
                                content
                            ));
                        }
                    } else {
                        output.push_str("Failed to extract results from API.");
                    }
                    self.cache_insert(cache_key.to_string(), output.clone());
                    return Ok(output);
                }
                Ok(r) => {
                    let status = r.status();
                    let err = anyhow::anyhow!("Tavily API error: {status}");
                    // Fail fast on non-retryable 4xx client errors (400/401/403/404/422).
                    let retryable =
                        status.is_server_error() || status.as_u16() == 429 || status.as_u16() == 408;
                    if !retryable {
                        return Err(err);
                    }
                    last_err = Some(err);
                    if attempt + 1 < MAX_RETRIES {
                        let delay = std::time::Duration::from_millis(500 * 2u64.pow(attempt));
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }
                Err(e) => {
                    last_err = Some(anyhow::anyhow!("Tavily request failed: {e}"));
                    if attempt + 1 < MAX_RETRIES {
                        let delay = std::time::Duration::from_millis(500 * 2u64.pow(attempt));
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("Tavily search failed after retries")))
    }
}
