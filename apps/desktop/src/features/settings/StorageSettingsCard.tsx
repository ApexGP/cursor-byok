import { useEffectOnActive } from "keepalive-for-react";
import { useState } from "react";
import { api, type StatisticsStorage, type StatisticsStorageScope } from "../../shared/api";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { Select } from "../../shared/ui/Select";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { errorMessage } from "../../shared/utils/error";
import cardStyles from "./SettingsCard.module.scss";

export function StorageSettingsCard() {
  const { dataVersion } = useAppStore();
  const message = useMessage();
  const [storage, setStorage] = useState<StatisticsStorage | null>(null);
  const [confirmClear, setConfirmClear] = useState(false);
  const [clearScope, setClearScope] = useState<StatisticsStorageScope>("details");
  const [clearing, setClearing] = useState(false);

  useEffectOnActive(() => {
    let active = true;
    void api.statisticsStorage()
      .then((next) => { if (active) setStorage(next); })
      .catch((cause) => { if (active) message(errorMessage(cause)); });
    return () => { active = false; };
  }, [dataVersion, message]);

  const clearStorage = async () => {
    try {
      setClearing(true);
      setStorage(await api.clearStatisticsStorage(clearScope));
      setConfirmClear(false);
      appStore.bumpDataVersion();
      message(clearScope === "all" ? t("全部统计数据已清理") : t("详细记录已清理"));
    } catch (cause) {
      message(errorMessage(cause));
    } finally {
      setClearing(false);
    }
  };

  const clearTitle = clearScope === "all" ? t("确定要清理全部统计数据吗？") : t("确定要清理详细记录吗？");
  const clearDescription = clearScope === "all"
    ? t("所有调用汇总、详细内容和追踪记录都会被删除。模型配置、CA 和应用设置不会受到影响，此操作无法撤销。")
    : t("仅删除请求、响应和追踪附件等详细内容，保留调用汇总、统计指标和配置。");

  return (
    <>
      <TitledCard title={t("存储管理")}>
        <div className={cardStyles.settingRow}>
          <div className={cardStyles.description}>
            <strong>{t("统计数据")}</strong>
            <small>
              {storage
                ? t("调用记录 {calls} 条 · 追踪记录 {traces} 条", { calls: storage.call_count, traces: storage.trace_count })
                : t("计算中…")}
            </small>
          </div>
          <button
            type="button"
            className={cardStyles.headerAction}
            onClick={() => { setClearScope("details"); setConfirmClear(true); }}
          >
            {t("清理存储空间")}
          </button>
        </div>
      </TitledCard>
      <ConfirmDialog
        open={confirmClear}
        title={clearTitle}
        busy={clearing}
        cancelLabel={t("取消")}
        confirmLabel={t("确认清理")}
        onCancel={() => setConfirmClear(false)}
        onConfirm={() => void clearStorage()}
      >
        <div className={cardStyles.confirmContent}>
          <Select
            value={clearScope}
            ariaLabel={t("清理范围")}
            options={[
              { value: "details", label: t("仅清理详细记录") },
              { value: "all", label: t("清理全部统计数据") },
            ]}
            onChange={(value) => setClearScope(value as StatisticsStorageScope)}
          />
          <small>{clearDescription}</small>
        </div>
      </ConfirmDialog>
    </>
  );
}
