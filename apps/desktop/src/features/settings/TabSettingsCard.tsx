import { useEffect, useState } from "react";
import cursorIconUrl from "../../shared/assets/icons/cursor.svg";
import { api, type TabMode, type TabSettings } from "../../shared/api";
import { useAppStore } from "../../shared/store/appStore";
import { Button } from "../../shared/ui/Button";
import { TextInput } from "../../shared/ui/FormControls";
import { Icon } from "../../shared/ui/Icon";
import { Select } from "../../shared/ui/Select";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { errorMessage } from "../../shared/utils/error";
import cardStyles from "./SettingsCard.module.scss";
import styles from "./TabSettingsCard.module.scss";

export function TabSettingsCard() {
  const { dataVersion } = useAppStore();
  const message = useMessage();
  const [settings, setSettings] = useState<TabSettings | null>(null);
  const [draft, setDraft] = useState<TabSettings>({ mode: "public", address: "" });
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let active = true;
    void api.tabSettings()
      .then((next) => { if (active) setSettings(next); })
      .catch((cause) => { if (active) message(errorMessage(cause)); });
    return () => { active = false; };
  }, [dataVersion, message]);

  useEffect(() => {
    if (settings && !editing) setDraft(settings);
  }, [settings, editing]);

  const edit = () => {
    if (!settings) return;
    setDraft(settings);
    setEditing(true);
  };

  const cancel = () => {
    if (settings) setDraft(settings);
    setEditing(false);
  };

  const save = async () => {
    try {
      if (draft.mode === "custom" && !draft.address.trim()) throw new Error(t("TAB 服务地址不能为空"));
      setSaving(true);
      const saved = await api.setTabSettings({ ...draft, address: draft.address.trim() });
      setSettings(saved);
      setDraft(saved);
      setEditing(false);
      message(t("TAB 设置已保存"));
    } catch (cause) {
      message(errorMessage(cause));
    } finally {
      setSaving(false);
    }
  };

  const modeLabel = (mode: TabMode) => {
    if (mode === "public") return t("使用公益服务");
    if (mode === "direct") return t("直连");
    return t("自定义");
  };
  const action = editing ? (
    <div className={cardStyles.actionGroup}>
      <Button size="small" disabled={saving} onClick={cancel}>{t("取消")}</Button>
      <Button variant="primary" size="small" disabled={saving} onClick={() => void save()}>{saving ? t("保存中…") : t("保存")}</Button>
    </div>
  ) : (
    <button type="button" className={cardStyles.headerAction} disabled={!settings} onClick={edit}>{t("编辑")}</button>
  );

  return <TitledCard
    title={<div className={styles.title}><Icon src={cursorIconUrl} size="1.1em" /><span>{t("TAB 设置")}</span></div>}
    action={action}
  >
    <div className={cardStyles.content}>
      {editing ? <>
        <div className={`${cardStyles.row} ${styles.stackRow}`}>
          <div className={cardStyles.description}>
            <strong>{t("TAB 选择")}</strong>
            <small>{t("控制 Cursor TAB 相关接口的连接方式。")}</small>
          </div>
          <div className={`${cardStyles.control} ${styles.stackControl}`}><Select
            value={draft.mode}
            ariaLabel={t("TAB 选择")}
            options={[
              { value: "public", label: t("使用公益服务") },
              { value: "direct", label: t("直连") },
              { value: "custom", label: t("自定义") },
            ]}
            onChange={(mode) => setDraft({ ...draft, mode: mode as TabMode })}
          /></div>
        </div>
        {draft.mode === "custom" && <div className={`${cardStyles.row} ${styles.stackRow}`}>
          <div className={cardStyles.description}>
            <strong>{t("TAB 服务地址")}</strong>
            <small>{t("原接口路径会追加到此服务地址。")}</small>
          </div>
          <div className={`${cardStyles.control} ${styles.stackControl}`}><TextInput
            value={draft.address}
            placeholder="https://tab.leokun.cn"
            aria-label={t("TAB 服务地址")}
            onChange={(event) => setDraft({ ...draft, address: event.target.value })}
            onKeyDown={(event) => { if (event.key === "Enter") void save(); }}
          /></div>
        </div>}
      </> : <>
        <div className={`${cardStyles.row} ${styles.stackRow}`}>
          <strong>{t("TAB 选择")}</strong>
          <span className={`${cardStyles.value} ${styles.stackValue}`}>{settings ? modeLabel(settings.mode) : t("加载中…")}</span>
        </div>
        {settings?.mode === "custom" && <div className={`${cardStyles.row} ${styles.stackRow}`}>
          <strong>{t("TAB 服务地址")}</strong>
          <span className={`${cardStyles.value} ${styles.stackValue}`}>{settings.address}</span>
        </div>}
      </>}
    </div>
  </TitledCard>;
}
