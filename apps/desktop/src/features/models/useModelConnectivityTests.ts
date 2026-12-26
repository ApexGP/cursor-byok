import { useCallback, useEffect, useRef, useState } from "react";
import { api, type Model } from "../../shared/api";
import { useMessage } from "../../shared/ui/message";
import { errorMessage, isAbortError } from "../../shared/utils/error";
import type { CursorModelTestState } from "./CursorModelTestResult";

export type ModelTestTarget = Pick<Model, "model_hash" | "display_name">;

type ActiveModelTest = {
  testId: string;
  controller: AbortController;
  cancelling: boolean;
};

export function useModelConnectivityTests() {
  const message = useMessage();
  const [testingModelHashes, setTestingModelHashes] = useState<Set<string>>(() => new Set());
  const [modelTestResults, setModelTestResults] = useState<Map<string, CursorModelTestState>>(() => new Map());
  const [batchTesting, setBatchTesting] = useState(false);
  const activeModelTests = useRef(new Map<string, ActiveModelTest>());
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    const tests = activeModelTests.current;
    return () => {
      mountedRef.current = false;
      for (const [modelHash, active] of tests) {
        if (!active.cancelling) {
          active.cancelling = true;
          active.controller.abort();
          void api.cancelModelTest(modelHash, active.testId).catch(() => {});
        }
      }
      tests.clear();
    };
  }, []);

  const cancelModelTest = useCallback(async (modelHash: string) => {
    const active = activeModelTests.current.get(modelHash);
    if (!active || active.cancelling) return;
    active.cancelling = true;
    active.controller.abort();
    try {
      await api.cancelModelTest(modelHash, active.testId);
    } catch (cause) {
      if (mountedRef.current) {
        message(t("取消测试失败：{error}", { error: errorMessage(cause) }), { duration: 5000 });
      }
    }
  }, [message]);

  const cancelAllModelTests = useCallback(async () => {
    await Promise.all([...activeModelTests.current.keys()].map((modelHash) => cancelModelTest(modelHash)));
  }, [cancelModelTest]);

  const testModel = useCallback(async (
    model: ModelTestTarget,
    notify = true,
  ): Promise<"success" | "failure" | "cancelled"> => {
    if (activeModelTests.current.has(model.model_hash)) {
      await cancelModelTest(model.model_hash);
      return "cancelled";
    }
    const active: ActiveModelTest = {
      testId: crypto.randomUUID(),
      controller: new AbortController(),
      cancelling: false,
    };
    activeModelTests.current.set(model.model_hash, active);
    setTestingModelHashes((current) => new Set(current).add(model.model_hash));
    try {
      const result = await api.testModel(model.model_hash, active.testId, active.controller.signal);
      if (mountedRef.current) {
        setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "success", result }));
        if (notify) {
          message(t("模型 {model} 连通性测试成功（{duration} ms）", {
            model: model.display_name,
            duration: result.duration_ms,
          }));
        }
      }
      return "success";
    } catch (cause) {
      if (active.cancelling || active.controller.signal.aborted || isAbortError(cause)) {
        if (mountedRef.current) {
          setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "cancelled" }));
        }
        return "cancelled";
      }
      const error = errorMessage(cause);
      if (mountedRef.current) {
        setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "error", error }));
        if (notify) message(t("连通性测试失败：{error}", { error }), { duration: 5000 });
      }
      return "failure";
    } finally {
      if (activeModelTests.current.get(model.model_hash) === active) {
        activeModelTests.current.delete(model.model_hash);
      }
      if (mountedRef.current) {
        setTestingModelHashes((current) => {
          const next = new Set(current);
          next.delete(model.model_hash);
          return next;
        });
      }
    }
  }, [cancelModelTest, message]);

  const testAllModels = useCallback(async (targets: readonly ModelTestTarget[]) => {
    if (!targets.length || batchTesting) return;
    setBatchTesting(true);
    try {
      const results = await Promise.all(targets.map((model) => testModel(model, false)));
      if (!mountedRef.current) return;
      const successful = results.filter((result) => result === "success").length;
      const failed = results.filter((result) => result === "failure").length;
      const cancelled = results.filter((result) => result === "cancelled").length;
      message(
        cancelled > 0
          ? t("连通性测试已取消：成功 {successful}，失败 {failed}", { successful, failed })
          : failed === 0
            ? t("全部 {count} 个模型连通性测试成功", { count: targets.length })
            : t("连通性测试完成：成功 {successful}，失败 {failed}", { successful, failed }),
        { duration: failed === 0 && cancelled === 0 ? 2400 : 5000 },
      );
    } finally {
      if (mountedRef.current) setBatchTesting(false);
    }
  }, [batchTesting, message, testModel]);

  return {
    testingModelHashes,
    modelTestResults,
    batchTesting,
    testModel,
    cancelModelTest,
    cancelAllModelTests,
    testAllModels,
  };
}
