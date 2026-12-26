import { appStore, useAppStore } from "../../shared/store/appStore";
import { Checkbox } from "../../shared/ui/Checkbox";
import { TitledCard } from "../../shared/ui/TitledCard";
import cardStyles from "./SettingsCard.module.scss";

export function ObservabilitySettingsCard() {
  const { detailed } = useAppStore();

  return (
    <TitledCard title={t("调用观测")}>
      <div className={cardStyles.settingRow}>
        <div className={cardStyles.description}>
          <strong>{t("详细模式")}</strong>
          <small>{t("额外保存完整请求和流响应；默认只保存时间、状态与用量。")}</small>
        </div>
        <Checkbox
          label={t("详细模式")}
          checked={detailed}
          onChange={(checked) => void appStore.updateDetailed(checked)}
        />
      </div>
    </TitledCard>
  );
}
