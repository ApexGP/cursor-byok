import { appStore, useAppStore } from "../../shared/store/appStore";
import { themeOptions } from "../../shared/theme/theme";
import { TitledCard } from "../../shared/ui/TitledCard";
import cardStyles from "./SettingsCard.module.scss";

export function ThemeSettingsCard() {
  const { theme } = useAppStore();

  return (
    <TitledCard title={t("主题")}>
      <div className={cardStyles.themeActions}>
        {themeOptions.map(({ id }) => (
          <button
            type="button"
            className={theme === id ? cardStyles.selected : ""}
            key={id}
            onClick={() => appStore.selectTheme(id)}
          >
            {id === "default-dark" ? t("默认暗色") : t("默认亮色")}
          </button>
        ))}
      </div>
    </TitledCard>
  );
}
