import { useEffect, useState } from "react";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { Button } from "../../shared/ui/Button";
import { FormField, TextInput } from "../../shared/ui/FormControls";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { errorMessage } from "../../shared/utils/error";
import cardStyles from "./SettingsCard.module.scss";

function parsePort(value: string, label: string): number {
  const trimmed = value.trim();
  if (!/^\d+$/.test(trimmed)) {
    throw new Error(t("{label}必须是 0–65535 之间的整数", { label }));
  }
  const port = Number(trimmed);
  if (!Number.isInteger(port) || port < 0 || port > 65_535) {
    throw new Error(t("{label}必须是 0–65535 之间的整数", { label }));
  }
  return port;
}

export function PortSettingsCard() {
  const { ports } = useAppStore();
  const message = useMessage();
  const [proxyPort, setProxyPort] = useState(String(ports.proxy_port));
  const [servicePort, setServicePort] = useState(String(ports.service_port));
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!editing) {
      setProxyPort(String(ports.proxy_port));
      setServicePort(String(ports.service_port));
    }
  }, [editing, ports.proxy_port, ports.service_port]);

  const edit = () => {
    setProxyPort(String(ports.proxy_port));
    setServicePort(String(ports.service_port));
    setEditing(true);
  };

  const cancel = () => {
    setProxyPort(String(ports.proxy_port));
    setServicePort(String(ports.service_port));
    setEditing(false);
  };

  const save = async () => {
    try {
      const next = {
        proxy_port: parsePort(proxyPort, t("代理端口")),
        service_port: parsePort(servicePort, t("服务端口")),
      };
      setSaving(true);
      if (await appStore.updatePorts(next)) {
        setEditing(false);
        message(t("端口设置已保存，重启软件后生效"), { duration: 4_000 });
      }
    } catch (cause) {
      message(errorMessage(cause));
    } finally {
      setSaving(false);
    }
  };

  const action = editing ? (
    <div className={cardStyles.actionGroup}>
      <Button size="small" disabled={saving} onClick={cancel}>{t("取消")}</Button>
      <Button variant="primary" size="small" disabled={saving} onClick={() => void save()}>
        {saving ? t("保存中…") : t("保存")}
      </Button>
    </div>
  ) : (
    <button type="button" className={cardStyles.headerAction} onClick={edit}>{t("编辑")}</button>
  );

  return (
    <TitledCard title={t("端口设置")} action={action}>
      <div className={cardStyles.content}>
        <div className={cardStyles.twoColumnFields}>
          {editing ? <>
            <FormField
              label={t("代理端口")}
              hint={t("Cursor 使用的本地代理端口；填写 0 时启动时随机选择。")}
            >
              <TextInput
                type="number"
                min={0}
                max={65535}
                step={1}
                value={proxyPort}
                onChange={(event) => setProxyPort(event.target.value)}
              />
            </FormField>
            <FormField
              label={t("服务端口")}
              hint={t("桌面前端连接的本地管理服务端口；填写 0 时启动时随机选择。")}
            >
              <TextInput
                type="number"
                min={0}
                max={65535}
                step={1}
                value={servicePort}
                onChange={(event) => setServicePort(event.target.value)}
              />
            </FormField>
          </> : <>
            <div className={cardStyles.keyValue}><strong>{t("代理端口")}</strong><span>{ports.proxy_port}</span></div>
            <div className={cardStyles.keyValue}><strong>{t("服务端口")}</strong><span>{ports.service_port}</span></div>
          </>}
        </div>
        <div className={cardStyles.footer}>
          <small>{t("端口被占用时会自动选择新的随机端口并保存。修改后需要重启软件才会生效。")}</small>
        </div>
      </div>
    </TitledCard>
  );
}
