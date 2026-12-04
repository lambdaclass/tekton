use axum::extract::{Query, State};
use axum::Json;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::auth::AdminUser;
use crate::error::AppError;

/// Physical NICs only. Container `ve-*` traffic is NATed out through the NIC and
/// tunnels like tailscale0 are re-sent over it encrypted, so counting them would double it.
const NET_DEVICES: &str = r#"device=~"en.+|eth.+""#;

/// How far back the cards look for the last sample. It doesn't depend on the chart
/// range, so a card shows the same value and age whatever range is picked.
const CARD_LOOKBACK: &str = "30d";

/// The averaging window for "Traffic now": 8 scrapes at 15s, fixed so that changing
/// the chart range doesn't change what "now" means.
const TRAFFIC_NOW_WINDOW: &str = "2m";

#[derive(Deserialize)]
pub struct ServerMetricsQuery {
    pub range: Option<String>,
}

type Point = [f64; 2];

#[derive(Serialize)]
pub struct UsageSeries {
    pub used: Vec<Point>,
    pub total: Option<f64>,
}

#[derive(Serialize)]
pub struct TrafficSeries {
    pub rx: Vec<Point>,
    pub tx: Vec<Point>,
}

/// What the cards show, read at `end` independently of the chart range.
#[derive(Serialize, Debug, PartialEq)]
pub struct CurrentValues {
    /// When node_exporter was last scraped (unix seconds), or `None` if it hasn't been
    /// in the last 30 days. Compare it with `end`, the server's clock, to tell if the
    /// values are stale.
    pub sampled_at: Option<f64>,
    /// Memory and disk as of the last sample, however old it is.
    pub memory_used: Option<f64>,
    pub memory_total: Option<f64>,
    pub disk_used: Option<f64>,
    pub disk_total: Option<f64>,
    /// Bytes/s averaged over the last 2 minutes; `None` without samples in that window.
    pub rx: Option<f64>,
    pub tx: Option<f64>,
}

#[derive(Serialize)]
pub struct ServerMetrics {
    pub range: String,
    pub start: f64,
    pub end: f64,
    pub step: u64,
    pub current: CurrentValues,
    pub memory: UsageSeries,
    pub disk: UsageSeries,
    pub network: TrafficSeries,
}

/// Maps a range to (seconds, step). Steps keep every range at ~240 points.
fn range_params(range: &str) -> Option<(u64, u64)> {
    match range {
        "1h" => Some((3_600, 15)),
        "6h" => Some((21_600, 90)),
        "24h" => Some((86_400, 360)),
        "7d" => Some((604_800, 2_520)),
        "30d" => Some((2_592_000, 10_800)),
        _ => None,
    }
}

#[derive(Deserialize)]
struct PromResponse<T> {
    data: T,
}

#[derive(Deserialize)]
struct MatrixData {
    result: Vec<MatrixSeries>,
}

#[derive(Deserialize)]
struct MatrixSeries {
    values: Vec<(f64, String)>,
}

#[derive(Deserialize)]
struct VectorData {
    result: Vec<VectorSample>,
}

#[derive(Deserialize)]
struct VectorSample {
    value: (f64, String),
}

fn parse_value(v: &str) -> Option<f64> {
    v.parse::<f64>().ok().filter(|v| v.is_finite())
}

async fn prom_get<T: DeserializeOwned>(
    client: &reqwest::Client,
    base_url: &str,
    path: &str,
    params: &[(&str, String)],
) -> Result<T, AppError> {
    let resp = client
        .get(format!("{base_url}{path}"))
        .query(params)
        .send()
        .await
        .map_err(|e| {
            tracing::warn!("Prometheus unreachable at {base_url}: {e}");
            AppError::UserError {
                code: "metrics_unavailable",
                message: "Prometheus is not reachable".into(),
            }
        })?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        tracing::error!("Prometheus query failed ({status}): {body}");
        return Err(AppError::Internal("Prometheus query failed".into()));
    }

    let parsed: PromResponse<T> = resp.json().await?;
    Ok(parsed.data)
}

async fn query_range(
    client: &reqwest::Client,
    base_url: &str,
    query: &str,
    start: u64,
    end: u64,
    step: u64,
) -> Result<Vec<Point>, AppError> {
    let data: MatrixData = prom_get(
        client,
        base_url,
        "/api/v1/query_range",
        &[
            ("query", query.to_string()),
            ("start", start.to_string()),
            ("end", end.to_string()),
            ("step", step.to_string()),
        ],
    )
    .await?;
    Ok(data
        .result
        .into_iter()
        .next()
        .map(|s| {
            s.values
                .into_iter()
                .filter_map(|(t, v)| parse_value(&v).map(|v| [t, v]))
                .collect()
        })
        .unwrap_or_default())
}

/// One value at `time`, or `None` when the query matches nothing.
async fn query_instant(
    client: &reqwest::Client,
    base_url: &str,
    query: &str,
    time: u64,
) -> Result<Option<f64>, AppError> {
    let data: VectorData = prom_get(
        client,
        base_url,
        "/api/v1/query",
        &[("query", query.to_string()), ("time", time.to_string())],
    )
    .await?;
    Ok(data
        .result
        .into_iter()
        .next()
        .and_then(|s| parse_value(&s.value.1)))
}

async fn current_values(
    client: &reqwest::Client,
    base_url: &str,
    at: u64,
) -> Result<CurrentValues, AppError> {
    let last = |metric: &str| format!("last_over_time({metric}[{CARD_LOOKBACK}])");
    let traffic =
        |metric: &str| format!("sum(rate({metric}{{{NET_DEVICES}}}[{TRAFFIC_NOW_WINDOW}]))");
    let q = |query: String| async move { query_instant(client, base_url, &query, at).await };

    let (sampled_at, memory_used, memory_total, disk_used, disk_total, rx, tx) = tokio::try_join!(
        // node_time_seconds is the host clock at each scrape, so its last value is
        // when node_exporter was last scraped.
        q(last("node_time_seconds")),
        q(format!(
            "{} - {}",
            last("node_memory_MemTotal_bytes"),
            last("node_memory_MemAvailable_bytes")
        )),
        q(last("node_memory_MemTotal_bytes")),
        q(format!(
            "{} - {}",
            last(r#"node_filesystem_size_bytes{mountpoint="/"}"#),
            last(r#"node_filesystem_avail_bytes{mountpoint="/"}"#)
        )),
        q(last(r#"node_filesystem_size_bytes{mountpoint="/"}"#)),
        q(traffic("node_network_receive_bytes_total")),
        q(traffic("node_network_transmit_bytes_total")),
    )?;

    Ok(CurrentValues {
        sampled_at,
        memory_used,
        memory_total,
        disk_used,
        disk_total,
        rx,
        tx,
    })
}

fn last_value(points: &[Point]) -> Option<f64> {
    points.last().map(|p| p[1])
}

/// GET /api/admin/server-metrics?range={1h|6h|24h|7d|30d}
/// Memory, root-disk and network history for the host, read from Prometheus.
pub async fn server_metrics(
    _admin: AdminUser,
    State(state): State<crate::AppState>,
    Query(q): Query<ServerMetricsQuery>,
) -> Result<Json<ServerMetrics>, AppError> {
    let range = q.range.unwrap_or_else(|| "24h".into());
    let (span, step) = range_params(&range)
        .ok_or_else(|| AppError::BadRequest(format!("Unknown range: {range}")))?;

    let end = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| AppError::Internal(e.to_string()))?
        .as_secs();
    let start = end - span;
    // rate() needs a window covering several scrapes, and at least one step so
    // coarse ranges don't skip traffic between samples.
    let rate_window = step.max(60);

    // Without a timeout a Prometheus that accepts but never answers hangs the page.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let base = state.config.prometheus_url.trim_end_matches('/');
    let q = |query: String| {
        let client = &client;
        async move { query_range(client, base, &query, start, end, step).await }
    };

    let (current, (mem_used, mem_total, disk_used, disk_total, rx, tx)) = tokio::try_join!(
        current_values(&client, base, end),
        async {
            tokio::try_join!(
                q("node_memory_MemTotal_bytes - node_memory_MemAvailable_bytes".into()),
                q("node_memory_MemTotal_bytes".into()),
                q(r#"node_filesystem_size_bytes{mountpoint="/"} - node_filesystem_avail_bytes{mountpoint="/"}"#.into()),
                q(r#"node_filesystem_size_bytes{mountpoint="/"}"#.into()),
                q(format!("sum(rate(node_network_receive_bytes_total{{{NET_DEVICES}}}[{rate_window}s]))")),
                q(format!("sum(rate(node_network_transmit_bytes_total{{{NET_DEVICES}}}[{rate_window}s]))")),
            )
        },
    )?;

    Ok(Json(ServerMetrics {
        range,
        start: start as f64,
        end: end as f64,
        step,
        current,
        memory: UsageSeries {
            used: mem_used,
            total: last_value(&mem_total),
        },
        disk: UsageSeries {
            used: disk_used,
            total: last_value(&disk_total),
        },
        network: TrafficSeries { rx, tx },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Query as AxumQuery;
    use axum::routing::get;
    use axum::Router;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<(String, String)>>>;

    /// A Prometheus whose instant queries answer from `answers` by a substring of the
    /// query, and match nothing otherwise. Records each (query, time) it gets.
    async fn mock_prometheus(answers: &'static [(&'static str, &'static str)]) -> (String, Seen) {
        let seen: Seen = Arc::default();
        let recorded = seen.clone();
        let app = Router::new().route(
            "/api/v1/query",
            get(move |AxumQuery(p): AxumQuery<HashMap<String, String>>| {
                let recorded = recorded.clone();
                async move {
                    let query = p["query"].clone();
                    recorded
                        .lock()
                        .unwrap()
                        .push((query.clone(), p["time"].clone()));
                    let result: Vec<_> = answers
                        .iter()
                        .find(|(needle, _)| query.contains(needle))
                        .map(|(_, v)| serde_json::json!({ "metric": {}, "value": [1.0, v] }))
                        .into_iter()
                        .collect();
                    axum::Json(serde_json::json!({
                        "status": "success",
                        "data": { "resultType": "vector", "result": result },
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), seen)
    }

    #[tokio::test]
    async fn current_values_come_from_fixed_windows_at_the_given_time() {
        let (url, seen) = mock_prometheus(&[
            ("node_time_seconds", "1759999990"),
            ("node_memory_MemTotal_bytes[30d]) - ", "17179869184"),
            ("node_memory_MemTotal_bytes", "68719476736"),
            (
                "node_filesystem_size_bytes{mountpoint=\"/\"}[30d]) - ",
                "483183820800",
            ),
            ("node_filesystem_size_bytes", "536870912000"),
            ("node_network_receive_bytes_total", "1250000"),
            ("node_network_transmit_bytes_total", "250000"),
        ])
        .await;

        let current = current_values(&reqwest::Client::new(), &url, 1_760_000_000)
            .await
            .unwrap();

        assert_eq!(
            current,
            CurrentValues {
                sampled_at: Some(1_759_999_990.0),
                memory_used: Some(16.0 * 1024f64.powi(3)),
                memory_total: Some(64.0 * 1024f64.powi(3)),
                disk_used: Some(450.0 * 1024f64.powi(3)),
                disk_total: Some(500.0 * 1024f64.powi(3)),
                rx: Some(1_250_000.0),
                tx: Some(250_000.0),
            }
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 7);
        assert!(seen.iter().all(|(_, time)| time == "1760000000"));
        let rx = seen
            .iter()
            .find(|(q, _)| q.contains("receive"))
            .map(|(q, _)| q.as_str());
        assert_eq!(
            rx,
            Some(r#"sum(rate(node_network_receive_bytes_total{device=~"en.+|eth.+"}[2m]))"#)
        );
    }

    #[tokio::test]
    async fn current_values_are_none_without_samples() {
        let (url, _) = mock_prometheus(&[]).await;

        let current = current_values(&reqwest::Client::new(), &url, 1_760_000_000)
            .await
            .unwrap();

        assert_eq!(current.sampled_at, None);
        assert_eq!(current.memory_used, None);
        assert_eq!(current.rx, None);
    }
}
