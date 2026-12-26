import type { ReactNode } from "react";
import type { CaState } from "../../shared/api";
import controls from "../../shared/ui/Controls.module.scss";
import styles from "./CursorSettings.module.scss";

export function CursorCaGate({ ca, busy, waitingForRefresh, onInitialize, onRefresh, children }: {
  ca: CaState | undefined;
  busy: boolean;
  waitingForRefresh: boolean;
  onInitialize: () => void;
  onRefresh: () => void;
  children: ReactNode;
}) {
  if (ca === "ready") return children;
  const installedLocally = ca === "untrusted";
  return <div className={styles.gate}>
    <strong>{installedLocally ? t("需要在系统中信任本地 CA") : t("需要先初始化本地 CA")}</strong>
    <span>{installedLocally ? t("请在终端中粘贴授权命令并输入密码，完成后点击下方按钮") : t("CA 仅保存在本机，用于安全解析 Cursor 的 HTTPS 请求。")}</span>
    <button className={controls.primary} disabled={busy} onClick={waitingForRefresh ? onRefresh : onInitialize}>{busy ? t("刷新中…") : waitingForRefresh ? t("我已初始化，刷新") : installedLocally ? t("打开终端安装 CA") : t("初始化 CA")}</button>
  </div>;
}

export function CursorModelGate({ ready, busy, onAdd, children }: {
  ready: boolean;
  busy: boolean;
  onAdd: () => void;
  children: ReactNode;
}) {
  if (ready) return children;
  return <div className={styles.gate}>
    <strong>{t("还没有可供 Cursor 使用的模型")}</strong>
    <span>{t("Cursor 接管已生效；添加模型配置后即可使用 BYOK 模型。")}</span>
    <button className={controls.primary} disabled={busy} onClick={onAdd}>{t("添加模型")}</button>
  </div>;
}
