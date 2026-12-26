import { useEffect, useState } from "react";
import { api, type ProxySettings, type ProxySettingsInput } from "../../shared/api";
import { useAppStore } from "../../shared/store/appStore";
import { Button } from "../../shared/ui/Button";
import { Checkbox } from "../../shared/ui/Checkbox";
import { TextInput } from "../../shared/ui/FormControls";
import { Select } from "../../shared/ui/Select";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { errorMessage } from "../../shared/utils/error";
import cardStyles from "./SettingsCard.module.scss";

const EMPTY_PROXY_DRAFT: ProxySettingsInput = {
  mode: "default",
  address: "",
  auth_enabled: false,
  username: "",
  password: "",
};

function toProxyDraft(settings: ProxySettings): ProxySettingsInput {
  return {
    mode: settings.mode,
    address: settings.address,
    auth_enabled: settings.auth_enabled,
    username: settings.username,
    password: "",
  };
}

export function ProxySettingsCard() {
  const { dataVersion } = useAppStore();
  const message = useMessage();
  const [settings, setSettings] = useState<ProxySettings | null>(null);
  const [draft, setDraft] = useState<ProxySettingsInput>(EMPTY_PROXY_DRAFT);
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let active = true;
    void api.proxySettings()
      .then((next) => { if (active) setSettings(next); })
      .catch((cause) => { if (active) message(errorMessage(cause)); });
    return () => { active = false; };
  }, [dataVersion, message]);

  useEffect(() => {
    if (settings && !editing) setDraft(toProxyDraft(settings));
  }, [settings, editing]);

  const edit = () => {
    if (!settings) return;
    setDraft(toProxyDraft(settings));
    setEditing(true);
  };

  const cancel = () => {
    if (settings) setDraft(toProxyDraft(settings));
    setEditing(false);
  };

  const save = async () => {
    try {
      setSaving(true);
      const saved = await api.setProxySettings({ ...draft, password: draft.password || undefined });
      setSettings(saved);
      setDraft(toProxyDraft(saved));
      setEditing(false);
      message(t("代理设置已保存"));
    } catch (cause) {
      message(errorMessage(cause));
    } finally {
      setSaving(false);
    }
  };

  const custom = draft.mode === "custom";
  const modeLabel = (mode: ProxySettingsInput["mode"]) => mode === "default" ? t("默认") : t("自定义");
  const action = editing ? (
    <div className={cardStyles.actionGroup}>
      <Button size="small" disabled={saving} onClick={cancel}>{t("取消")}</Button>
      <Button variant="primary" size="small" disabled={saving} onClick={() => void save()}>{saving ? t("保存中…") : t("保存")}</Button>
    </div>
  ) : (
    <button type="button" className={cardStyles.headerAction} disabled={!settings} onClick={edit}>
      {t("编辑")}
    </button>
  );

  return <TitledCard title={t("代理设置")} action={action}>
    <div className={cardStyles.content}>
      {editing ? <>
        <div className={cardStyles.row}>
          <strong>{t("代理方式")}</strong>
          <div className={cardStyles.control}><Select ariaLabel={t("代理方式")} value={draft.mode} options={[{ value: "default", label: t("默认") }, { value: "custom", label: t("自定义") }]} onChange={(mode) => setDraft({ ...draft, mode: mode as ProxySettingsInput["mode"] })} /></div>
        </div>
        {custom && <div className={cardStyles.fields}>
          <div className={cardStyles.row}>
            <strong>{t("代理地址")}</strong>
            <div className={cardStyles.control}><TextInput value={draft.address} placeholder="http://127.0.0.1:7890" onChange={(event) => setDraft({ ...draft, address: event.target.value })} /></div>
          </div>
          <div className={cardStyles.row}>
            <strong>{t("认证")}</strong>
            <Checkbox checked={draft.auth_enabled} label={t("代理需要认证")} onChange={(auth_enabled) => setDraft({ ...draft, auth_enabled })} />
          </div>
          {draft.auth_enabled && <div className={cardStyles.fields}>
            <div className={cardStyles.row}>
              <strong>{t("用户名")}</strong>
              <div className={cardStyles.control}><TextInput value={draft.username} autoComplete="off" onChange={(event) => setDraft({ ...draft, username: event.target.value })} /></div>
            </div>
            <div className={cardStyles.row}>
              <strong>{t("密码")}</strong>
              <div className={cardStyles.control}><TextInput type="password" value={draft.password ?? ""} autoComplete="new-password" placeholder={settings?.has_password ? t("留空表示保留当前密码") : ""} onChange={(event) => setDraft({ ...draft, password: event.target.value })} /></div>
            </div>
          </div>}
        </div>}
      </> : <>
        <div className={cardStyles.row}><strong>{t("代理方式")}</strong><span className={cardStyles.value}>{settings ? modeLabel(settings.mode) : t("加载中…")}</span></div>
        {settings?.mode === "custom" && <div className={cardStyles.fields}>
          <div className={cardStyles.row}><strong>{t("代理地址")}</strong><span className={cardStyles.value}>{settings.address}</span></div>
          <div className={cardStyles.row}><strong>{t("认证")}</strong><span className={cardStyles.value}>{settings.auth_enabled ? t("已启用") : t("未启用")}</span></div>
          {settings.auth_enabled && <>
            <div className={cardStyles.row}><strong>{t("用户名")}</strong><span className={cardStyles.value}>{settings.username || "—"}</span></div>
            <div className={cardStyles.row}><strong>{t("密码")}</strong><span className={cardStyles.value}>{settings.has_password ? t("已设置") : t("未设置")}</span></div>
          </>}
        </div>}
      </>}
    </div>
  </TitledCard>;
}
