import { useEffect, useRef, useState } from "react";
import { api, type Overview } from "../../shared/api";
import { message } from "../../shared/ui/message";
import { errorMessage, isAbortError } from "../../shared/utils/error";

export type OverviewTimeRange = {
  startMs: number;
  endMs: number;
};

export const EMPTY_OVERVIEW: Overview = {
  metrics: {
    llm_calls: 0,
    successful_calls: 0,
    failed_calls: 0,
    token_usage: 0,
    prompt_tokens: 0,
    input_tokens: 0,
    cache_read_tokens: 0,
    cache_write_tokens: 0,
    output_tokens: 0,
  },
  token_usage_granularity: "day",
  token_usage_series: [],
};

type UseOverviewOptions = {
  range: OverviewTimeRange | null;
  appliedModels: readonly string[];
  refreshKey: number;
};

export function useOverview({ range, appliedModels, refreshKey }: UseOverviewOptions) {
  const [rangeOverview, setRangeOverview] = useState<Overview>(EMPTY_OVERVIEW);
  const [calendarOverview, setCalendarOverview] = useState<Overview>(EMPTY_OVERVIEW);
  const [rangeBusy, setRangeBusy] = useState(false);
  const [calendarBusy, setCalendarBusy] = useState(false);
  const [rangeError, setRangeError] = useState<string | null>(null);
  const [calendarError, setCalendarError] = useState<string | null>(null);
  const lastReportedErrorRef = useRef<string | null>(null);

  useEffect(() => {
    lastReportedErrorRef.current = null;
  }, [refreshKey]);

  useEffect(() => {
    if (!range) {
      setRangeBusy(false);
      return;
    }

    const controller = new AbortController();
    setRangeBusy(true);
    void api.overview(
      {
        startMs: range.startMs,
        endMs: range.endMs,
        ...(appliedModels.length > 0 ? { modelHashes: [...appliedModels] } : {}),
      },
      controller.signal,
    ).then((next) => {
      if (controller.signal.aborted) return;
      setRangeOverview(next);
      setRangeError(null);
      lastReportedErrorRef.current = null;
    }).catch((cause) => {
      if (controller.signal.aborted || isAbortError(cause)) return;
      const nextError = errorMessage(cause);
      setRangeError(nextError);
      if (nextError !== lastReportedErrorRef.current) {
        lastReportedErrorRef.current = nextError;
        message(nextError);
      }
    }).finally(() => {
      if (!controller.signal.aborted) setRangeBusy(false);
    });

    return () => {
      controller.abort();
    };
  }, [range, appliedModels, refreshKey]);

  useEffect(() => {
    const controller = new AbortController();
    setCalendarBusy(true);
    void api.overview(
      appliedModels.length > 0 ? { modelHashes: [...appliedModels] } : undefined,
      controller.signal,
    ).then((next) => {
      if (controller.signal.aborted) return;
      setCalendarOverview(next);
      setCalendarError(null);
      lastReportedErrorRef.current = null;
    }).catch((cause) => {
      if (controller.signal.aborted || isAbortError(cause)) return;
      const nextError = errorMessage(cause);
      setCalendarError(nextError);
      if (nextError !== lastReportedErrorRef.current) {
        lastReportedErrorRef.current = nextError;
        message(nextError);
      }
    }).finally(() => {
      if (!controller.signal.aborted) setCalendarBusy(false);
    });

    return () => {
      controller.abort();
    };
  }, [appliedModels, refreshKey]);

  return {
    rangeOverview,
    calendarOverview,
    busy: rangeBusy || calendarBusy,
    rangeBusy,
    calendarBusy,
    error: rangeError ?? calendarError,
  };
}
