import { useRef } from "react";
import { commitPromptLocale, type Locale } from "../../i18n/runtime";
import { resolveSystemLocale, setLocalePreference, useI18n, type LocalePreference } from "../../i18n/store";
import { api } from "../../shared/api";
import { Select } from "../../shared/ui/Select";
import { TitledCard } from "../../shared/ui/TitledCard";
import cardStyles from "./SettingsCard.module.scss";

export function LanguageSettingsCard() {
  const { preference, locale } = useI18n();
  const syncSeq = useRef(0);

  const handleChange = (value: string) => {
    const nextPreference = value as LocalePreference;
    setLocalePreference(nextPreference);
    const nextLocale: Locale = nextPreference === "system" ? resolveSystemLocale() : nextPreference;
    const nextPromptLocale = commitPromptLocale(nextLocale);
    const seq = ++syncSeq.current;
    void api.commitSettings(nextLocale)
      .then((loaded) => {
        if (seq !== syncSeq.current) return;
        if (!loaded.prompt.trim() && loaded.prompt_locale !== nextPromptLocale) {
          return api.setCommitSettings({
            model_id: loaded.model_id,
            prompt: "",
            prompt_locale: nextPromptLocale,
          });
        }
      })
      .catch(() => {});
  };

  return (
    <TitledCard title={t("语言")}>
      <div className={cardStyles.settingRow}>
        <div className={cardStyles.description}>
          <strong>{t("界面语言")}</strong>
          <small>
            {t("默认跟随操作系统；不支持的系统语言使用英文。当前：{language}", {
              language: locale === "zh-CN" ? "简体中文" : locale === "pt-BR" ? "Português (Brasil)" : "English",
            })}
          </small>
        </div>
        <div className={cardStyles.compactControl}>
          <Select
            value={preference}
            ariaLabel={t("界面语言")}
            options={[
              { value: "system", label: t("跟随系统") },
              { value: "zh-CN", label: "简体中文" },
              { value: "en-US", label: "English" },
              { value: "pt-BR", label: "Português (Brasil)" },
            ]}
            onChange={handleChange}
          />
        </div>
      </div>
    </TitledCard>
  );
}
