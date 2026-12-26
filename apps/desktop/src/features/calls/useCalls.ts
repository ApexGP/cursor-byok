import { useCallback, useEffect, useRef, useState } from "react";
import { api, type LlmCall } from "../../shared/api";
import { useAppStore } from "../../shared/store/appStore";
import { message } from "../../shared/ui/message";
import { errorMessage, isAbortError } from "../../shared/utils/error";

const CALL_REFRESH_INTERVAL_MS = 2_000;

export function useCalls() {
  const { dataVersion } = useAppStore();
  const [calls, setCalls] = useState<LlmCall[]>([]);
  const [error, setError] = useState<string | null>(null);
  const inFlightRef = useRef(false);
  const controllerRef = useRef<AbortController | null>(null);
  const lastReportedErrorRef = useRef<string | null>(null);
  const dataVersionRef = useRef(dataVersion);
  const lastSyncedVersionRef = useRef(dataVersion);
  dataVersionRef.current = dataVersion;

  const fetchCalls = useCallback((options?: { force?: boolean }) => {
    const force = options?.force === true;
    if (!force) {
      if (document.visibilityState !== "visible" || inFlightRef.current) return;
    } else {
      controllerRef.current?.abort();
      lastReportedErrorRef.current = null;
    }

    const controller = new AbortController();
    controllerRef.current = controller;
    inFlightRef.current = true;

    void api.calls(controller.signal).then((next) => {
      if (controller.signal.aborted || controllerRef.current !== controller) return;
      setCalls(next);
      setError(null);
      lastReportedErrorRef.current = null;
    }).catch((cause) => {
      if (controller.signal.aborted || isAbortError(cause) || controllerRef.current !== controller) return;
      const nextError = errorMessage(cause);
      setError(nextError);
      if (nextError !== lastReportedErrorRef.current) {
        lastReportedErrorRef.current = nextError;
        message(nextError);
      }
    }).finally(() => {
      if (controllerRef.current === controller) {
        controllerRef.current = null;
        inFlightRef.current = false;
      }
    });
  }, []);

  useEffect(() => {
    const refreshWhenVisible = () => fetchCalls();
    if (lastSyncedVersionRef.current !== dataVersionRef.current) {
      lastSyncedVersionRef.current = dataVersionRef.current;
      lastReportedErrorRef.current = null;
    }
    refreshWhenVisible();
    const interval = window.setInterval(refreshWhenVisible, CALL_REFRESH_INTERVAL_MS);
    window.addEventListener("focus", refreshWhenVisible);
    document.addEventListener("visibilitychange", refreshWhenVisible);
    return () => {
      window.clearInterval(interval);
      window.removeEventListener("focus", refreshWhenVisible);
      document.removeEventListener("visibilitychange", refreshWhenVisible);
      controllerRef.current?.abort();
      controllerRef.current = null;
      inFlightRef.current = false;
    };
  }, [fetchCalls]);

  useEffect(() => {
    if (lastSyncedVersionRef.current === dataVersion) return;
    lastSyncedVersionRef.current = dataVersion;
    fetchCalls({ force: true });
  }, [dataVersion, fetchCalls]);

  return { calls, error };
}
