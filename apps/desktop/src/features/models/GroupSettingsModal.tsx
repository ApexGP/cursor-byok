import { useEffect, useState } from "react";
import { api, type ModelInput } from "../../shared/api";
import { appStore } from "../../shared/store/appStore";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import { Modal } from "../../shared/ui/Modal";
import { useMessage } from "../../shared/ui/message";
import { errorMessage } from "../../shared/utils/error";
import { modelProviderDomain } from "../../shared/utils/modelProvider";
import type { CursorModelGroup } from "./CursorModelCards";
import styles from "./CursorSettings.module.scss";
import { modelInput } from "./modelDraft";

export function GroupSettingsModal({ group, disabled, onClose }: {
  group: CursorModelGroup | null;
  disabled: boolean;
  onClose: () => void;
}) {
  const message = useMessage();
  const [groupNameDraft, setGroupNameDraft] = useState("");
  const [groupBaseUrlDraft, setGroupBaseUrlDraft] = useState("");
  const [groupApiKeyDraft, setGroupApiKeyDraft] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!group) return;
    setGroupNameDraft(group.models.find((model) => model.group_name?.trim())?.group_name?.trim() ?? "");
    setGroupBaseUrlDraft(sharedValue(group.models.map((model) => model.base_url)) ?? "");
    setGroupApiKeyDraft(sharedValue(group.models.map((model) => model.api_key)) ?? "");
  }, [group]);

  const save = async () => {
    if (!group) return;
    const group_name = groupNameDraft.trim() || null;
    const base_url = groupBaseUrlDraft.trim();
    const api_key = groupApiKeyDraft.trim();
    setBusy(true);
    let updatedCount = 0;
    try {
      for (const model of group.models) {
        const input: ModelInput = {
          ...modelInput(model),
          group_name,
          ...(base_url ? { base_url } : {}),
          ...(api_key ? { api_key } : {}),
        };
        if (
          input.group_name === (model.group_name ?? null)
          && input.base_url === model.base_url
          && input.api_key === model.api_key
        ) {
          continue;
        }
        await api.updateModel(model.model_hash, input);
        updatedCount += 1;
      }
      if (updatedCount > 0) await appStore.refreshModels();
      onClose();
    } catch (cause) {
      if (updatedCount > 0) await appStore.refreshModels();
      message(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  const groupNamePlaceholder = group
    ? sharedValue(group.models.map((model) => modelProviderDomain(model.base_url))) ?? group.label
    : "";

  return (
    <Modal
      open={group !== null}
      title={t("分组设置")}
      busy={busy || disabled}
      onClose={onClose}
      onSubmit={() => void save()}
      submitLabel={t("保存")}
    >
      {group && <div className={styles.editor}>
        <FormField label={t("分组名称")} hint={t("应用于该分组下的全部模型，并作为 Cursor 模型选择器中的徽章标签；清空则恢复显示服务器域名。")}>
          <TextInput
            placeholder={groupNamePlaceholder}
            value={groupNameDraft}
            onChange={(event) => setGroupNameDraft(event.target.value)}
          />
        </FormField>
        <FormField label={t("服务器地址")} hint={t("修改后应用于该分组下的全部模型；留空保持各模型现有配置不变。")}>
          <TextInput
            placeholder={t("留空保持不变")}
            value={groupBaseUrlDraft}
            onChange={(event) => setGroupBaseUrlDraft(event.target.value)}
          />
        </FormField>
        <FormField label="API Key" hint={t("修改后应用于该分组下的全部模型；留空保持各模型现有配置不变。")}>
          <SecretTextInput
            placeholder={t("留空保持不变")}
            autoComplete="off"
            value={groupApiKeyDraft}
            onChange={(event) => setGroupApiKeyDraft(event.target.value)}
          />
        </FormField>
      </div>}
    </Modal>
  );
}

/** 组内所有模型取值一致时返回该值，否则返回 null（表单留空表示保持不变）。 */
function sharedValue(values: string[]): string | null {
  const [first, ...rest] = values;
  if (first === undefined) return null;
  return rest.every((value) => value === first) ? first : null;
}
