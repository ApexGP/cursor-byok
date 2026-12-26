import { useEffect } from "react";
import { api } from "../../shared/api";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { useMessage } from "../../shared/ui/message";
import { errorMessage } from "../../shared/utils/error";
import styles from "./CursorSettings.module.scss";

export function CaInstallDialog({ command, onClose, onOpenedTerminal }: {
  command: string | null;
  onClose: () => void;
  onOpenedTerminal: () => void;
}) {
  const message = useMessage();

  useEffect(() => {
    if (!command) return;
    let active = true;
    void api.copyCursorText(command).catch((cause) => {
      if (active) message(errorMessage(cause));
    });
    return () => { active = false; };
  }, [command, message]);

  const openTerminal = () => {
    if (command) {
      void api.openCursorCaInstallTerminal().catch((cause) => message(errorMessage(cause)));
    }
    onOpenedTerminal();
  };

  return (
    <ConfirmDialog
      open={command !== null}
      title={t("安装本地 CA")}
      cancelLabel={t("关闭")}
      confirmLabel={t("打开终端")}
      onCancel={onClose}
      onConfirm={openTerminal}
    >
      <div className={styles.editor}>
        <strong>{t("需要授权安装证书")}</strong>
        <span>{t("安装命令已自动复制。点击“打开终端”，将命令粘贴到终端中执行，并按提示输入密码。")}</span>
        <pre className={styles.command}>{command}</pre>
      </div>
    </ConfirmDialog>
  );
}
