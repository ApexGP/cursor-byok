//! Provides aggregate data for the control API.
//! Efficient database aggregates for the desktop overview.

use std::collections::BTreeMap;

use chrono::Utc;
use sqlx::Row;

use crate::{
    model::{Overview, OverviewMetrics, TokenUsageBucket, TokenUsageGranularity},
    Result,
};

use super::Store;

const OVERVIEW_DAYS: u64 = 365;
const MAX_RANGE_BUCKETS: i64 = 60;
const MAX_EXPLICIT_BUCKETS: i64 = 1440;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

impl Store {
    pub async fn overview(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&[String]>,
        bucket_ms: Option<i64>,
    ) -> Result<Overview> {
        let model_hashes_json = model_hashes
            .filter(|hashes| !hashes.is_empty())
            .map(serde_json::to_string)
            .transpose()?;
        let metrics_row = sqlx::query(&format!(
            "SELECT
                COALESCE(SUM(status != 'running'), 0) AS llm_calls,
                COALESCE(SUM(status = 'completed'), 0) AS successful_calls,
                COALESCE(SUM(status NOT IN ('running', 'completed')), 0) AS failed_calls,
                COALESCE(SUM({fresh_input}), 0) AS input_tokens,
                COALESCE(SUM(COALESCE(cache_read_tokens, 0)), 0) AS cache_read_tokens,
                COALESCE(SUM(COALESCE(cache_write_tokens, 0)), 0) AS cache_write_tokens,
                COALESCE(SUM(COALESCE(output_tokens, 0)), 0) AS output_tokens
             FROM llm_calls
             WHERE (? IS NULL OR created_at_ms >= ?)
               AND (? IS NULL OR created_at_ms < ?)
               AND (? IS NULL OR model_hash IN (SELECT value FROM json_each(?)))",
            fresh_input = fresh_input_sql(),
        ))
        .bind(start_ms)
        .bind(start_ms)
        .bind(end_ms)
        .bind(end_ms)
        .bind(model_hashes_json.as_deref())
        .bind(model_hashes_json.as_deref())
        .fetch_one(&self.pool)
        .await?;

        let input_tokens = non_negative(metrics_row.try_get("input_tokens")?);
        let cache_read_tokens = non_negative(metrics_row.try_get("cache_read_tokens")?);
        let cache_write_tokens = non_negative(metrics_row.try_get("cache_write_tokens")?);
        let output_tokens = non_negative(metrics_row.try_get("output_tokens")?);
        let prompt_tokens = saturating_sum(&[input_tokens, cache_read_tokens, cache_write_tokens]);
        let metrics = OverviewMetrics {
            llm_calls: metrics_row.try_get("llm_calls")?,
            successful_calls: metrics_row.try_get("successful_calls")?,
            failed_calls: metrics_row.try_get("failed_calls")?,
            token_usage: prompt_tokens.saturating_add(output_tokens),
            prompt_tokens,
            input_tokens,
            cache_read_tokens,
            cache_write_tokens,
            output_tokens,
        };

        let (token_usage_granularity, bucket_ms, series_start_ms, bucket_count) =
            token_usage_buckets(start_ms, end_ms, bucket_ms);
        let rows = sqlx::query(&format!(
            "SELECT
                (created_at_ms / {bucket_ms}) * {bucket_ms} AS bucket_start_ms,
                COALESCE(SUM({fresh_input}), 0) AS input_tokens,
                COALESCE(SUM(COALESCE(cache_read_tokens, 0)), 0) AS cache_read_tokens,
                COALESCE(SUM(COALESCE(cache_write_tokens, 0)), 0) AS cache_write_tokens,
                COALESCE(SUM(COALESCE(output_tokens, 0)), 0) AS output_tokens
             FROM llm_calls
             WHERE created_at_ms >= ?
               AND (? IS NULL OR created_at_ms < ?)
               AND (? IS NULL OR model_hash IN (SELECT value FROM json_each(?)))
             GROUP BY bucket_start_ms
             ORDER BY bucket_start_ms",
            fresh_input = fresh_input_sql(),
        ))
        .bind(start_ms.unwrap_or(series_start_ms).max(series_start_ms))
        .bind(end_ms)
        .bind(end_ms)
        .bind(model_hashes_json.as_deref())
        .bind(model_hashes_json.as_deref())
        .fetch_all(&self.pool)
        .await?;
        let mut recorded = rows
            .into_iter()
            .map(|row| {
                let bucket_start_ms: i64 = row.try_get("bucket_start_ms")?;
                Ok((
                    bucket_start_ms,
                    TokenUsageBucket {
                        bucket_start_ms,
                        input_tokens: non_negative(row.try_get("input_tokens")?),
                        cache_read_tokens: non_negative(row.try_get("cache_read_tokens")?),
                        cache_write_tokens: non_negative(row.try_get("cache_write_tokens")?),
                        output_tokens: non_negative(row.try_get("output_tokens")?),
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let token_usage_series = (0..bucket_count)
            .map(|offset| series_start_ms.saturating_add(offset.saturating_mul(bucket_ms)))
            .map(|bucket_start_ms| {
                recorded
                    .remove(&bucket_start_ms)
                    .unwrap_or(TokenUsageBucket {
                        bucket_start_ms,
                        ..TokenUsageBucket::default()
                    })
            })
            .collect();

        Ok(Overview {
            metrics,
            token_usage_granularity,
            token_usage_series,
        })
    }
}

fn token_usage_buckets(
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    requested_bucket_ms: Option<i64>,
) -> (TokenUsageGranularity, i64, i64, i64) {
    if let (Some(start_ms), Some(end_ms)) = (start_ms, end_ms) {
        let duration_ms = end_ms.saturating_sub(start_ms).max(1);
        let explicit_bucket_ms = requested_bucket_ms.filter(|bucket_ms| *bucket_ms >= MINUTE_MS);
        let bucket_ms = explicit_bucket_ms.unwrap_or({
            if duration_ms <= HOUR_MS {
                MINUTE_MS
            } else if duration_ms <= MAX_RANGE_BUCKETS * HOUR_MS {
                HOUR_MS
            } else {
                DAY_MS
            }
        });
        let granularity = if bucket_ms < HOUR_MS {
            TokenUsageGranularity::Minute
        } else if bucket_ms < DAY_MS {
            TokenUsageGranularity::Hour
        } else {
            TokenUsageGranularity::Day
        };
        let max_buckets = if explicit_bucket_ms.is_some() {
            MAX_EXPLICIT_BUCKETS
        } else {
            MAX_RANGE_BUCKETS
        };
        let last_bucket_ms = end_ms.saturating_sub(1).div_euclid(bucket_ms) * bucket_ms;
        let first_bucket_ms = start_ms.div_euclid(bucket_ms) * bucket_ms;
        let bucket_count =
            ((last_bucket_ms - first_bucket_ms).div_euclid(bucket_ms) + 1).clamp(1, max_buckets);
        let series_start_ms =
            last_bucket_ms.saturating_sub((bucket_count - 1).saturating_mul(bucket_ms));
        return (granularity, bucket_ms, series_start_ms, bucket_count);
    }

    let today_start_ms = Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map(|value| value.and_utc().timestamp_millis())
        .unwrap_or(0);
    let series_start_ms = today_start_ms.saturating_sub(
        i64::try_from(OVERVIEW_DAYS - 1)
            .unwrap_or(0)
            .saturating_mul(DAY_MS),
    );
    (
        TokenUsageGranularity::Day,
        DAY_MS,
        series_start_ms,
        i64::try_from(OVERVIEW_DAYS).unwrap_or(0),
    )
}

fn fresh_input_sql() -> &'static str {
    "CASE
        WHEN request_type = 'anthropic' THEN MAX(0, COALESCE(input_tokens, 0))
        ELSE MAX(0, COALESCE(input_tokens, 0)
            - COALESCE(cache_read_tokens, 0)
            - COALESCE(cache_write_tokens, 0))
     END"
}

fn non_negative(value: i64) -> i64 {
    value.max(0)
}

fn saturating_sum(values: &[i64]) -> i64 {
    values
        .iter()
        .fold(0_i64, |total, value| total.saturating_add(*value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NewLlmCall, ProviderType, Usage};

    async fn record_call(
        store: &Store,
        call_id: &str,
        model_hash: &str,
        request_type: ProviderType,
        terminal_status: Option<&str>,
        usage: Usage,
    ) {
        store
            .start_llm_call(&NewLlmCall {
                call_id: call_id.into(),
                run_id: format!("run-{call_id}"),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                model_hash: model_hash.into(),
                provider_type: request_type,
                provider_url: "https://example.com/v1/chat/completions".into(),
                request_type,
                request_url: "https://example.com/v1/chat/completions".into(),
                model_id: model_hash.into(),
                display_name: model_hash.into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            })
            .await
            .unwrap();
        store.record_llm_usage(call_id, usage).await.unwrap();
        if let Some(status) = terminal_status {
            store
                .finish_llm_call(call_id, status, None, 10, None, None)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn overview_aggregates_call_outcomes_tokens_and_model_filters_in_one_pass() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("overview.db").display()
        ))
        .await
        .unwrap();

        let empty = store.overview(None, None, None, None).await.unwrap();
        assert_eq!(empty.metrics, OverviewMetrics::default());

        record_call(
            &store,
            "c1",
            "model-a",
            ProviderType::OpenAiChat,
            Some("completed"),
            Usage {
                input_tokens: Some(100),
                cache_read_tokens: Some(20),
                cache_write_tokens: Some(10),
                output_tokens: Some(50),
                ..Default::default()
            },
        )
        .await;
        record_call(
            &store,
            "c2",
            "model-a",
            ProviderType::Anthropic,
            Some("error"),
            Usage {
                input_tokens: Some(80),
                cache_read_tokens: Some(30),
                cache_write_tokens: Some(5),
                output_tokens: Some(25),
                ..Default::default()
            },
        )
        .await;
        record_call(
            &store,
            "c3",
            "model-b",
            ProviderType::OpenAiResponses,
            Some("cancelled"),
            Usage {
                input_tokens: Some(60),
                cache_read_tokens: Some(10),
                cache_write_tokens: Some(0),
                output_tokens: Some(15),
                ..Default::default()
            },
        )
        .await;
        // Still running: excluded from call totals, tokens still counted.
        record_call(
            &store,
            "c4",
            "model-a",
            ProviderType::OpenAiChat,
            None,
            Usage {
                input_tokens: Some(40),
                cache_read_tokens: Some(5),
                cache_write_tokens: Some(0),
                output_tokens: Some(10),
                ..Default::default()
            },
        )
        .await;

        let all = store.overview(None, None, None, None).await.unwrap();
        let empty_slice = store.overview(None, None, Some(&[]), None).await.unwrap();
        assert_eq!(all.metrics, empty_slice.metrics);
        assert_eq!(all.metrics.llm_calls, 3);
        assert_eq!(all.metrics.successful_calls, 1);
        assert_eq!(all.metrics.failed_calls, 2);
        assert_eq!(
            all.metrics.successful_calls + all.metrics.failed_calls,
            all.metrics.llm_calls
        );
        // Fresh input: c1=(100-20-10)=70, c2=80 (anthropic), c3=(60-10)=50, c4=(40-5)=35 => 235
        assert_eq!(all.metrics.input_tokens, 235);
        assert_eq!(all.metrics.cache_read_tokens, 65);
        assert_eq!(all.metrics.cache_write_tokens, 15);
        assert_eq!(all.metrics.prompt_tokens, 315);
        assert_eq!(all.metrics.output_tokens, 100);
        assert_eq!(all.metrics.token_usage, 415);

        let only_a = store
            .overview(None, None, Some(&["model-a".to_owned()]), None)
            .await
            .unwrap();
        assert_eq!(only_a.metrics.llm_calls, 2);
        assert_eq!(only_a.metrics.successful_calls, 1);
        assert_eq!(only_a.metrics.failed_calls, 1);
        assert_eq!(only_a.metrics.input_tokens, 185);
        assert_eq!(only_a.metrics.cache_read_tokens, 55);
        assert_eq!(only_a.metrics.cache_write_tokens, 15);
        assert_eq!(only_a.metrics.output_tokens, 85);
    }
}
