import { useCallback, useEffect, useState } from "react";
import { api, type Model } from "../../shared/api";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { Modal } from "../../shared/ui/Modal";
import { Switch } from "../../shared/ui/Switch";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { addIcon } from "../../shared/ui/icons";
import { useMessage } from "../../shared/ui/message";
import { errorMessage } from "../../shared/utils/error";
import { PageActions } from "../../shell/PageActions";
import { PageContent } from "../../shell/layout/PageContent";
import { CaInstallDialog } from "./CaInstallDialog";
import { CursorCaGate, CursorModelGate } from "./CursorGates";
import { CursorModelCards, cursorModelGroups, type CursorModelGroup, type CursorModelGrouping } from "./CursorModelCards";
import { CursorModelEditor } from "./CursorModelEditor";
import { CursorModelTestResult } from "./CursorModelTestResult";
import styles from "./CursorSettings.module.scss";
import { GroupSettingsModal } from "./GroupSettingsModal";
import { draftFromModel, draftInput, duplicateModelInput, emptyCursorModelDraft, parseHeaders, type CursorModelDraft } from "./modelDraft";
import { useModelConnectivityTests } from "./useModelConnectivityTests";

export function CursorSettingsPage() {
  const { models, defaultModelId, cursorHarness, cursorBusy } = useAppStore();
  const message = useMessage();
  const [draft, setDraft] = useState<CursorModelDraft | null>(null);
  const [editing, setEditing] = useState<Model | null>(null);
  const [modelOptions, setModelOptions] = useState<string[]>([]);
  const [discovering, setDiscovering] = useState(false);
  const [caCommand, setCaCommand] = useState<string | null>(null);
  const [waitingForCaRefresh, setWaitingForCaRefresh] = useState(false);
  const [deleting, setDeleting] = useState<Model | null>(null);
  const [confirmDisableTakeover, setConfirmDisableTakeover] = useState(false);
  const [savingAndTesting, setSavingAndTesting] = useState(false);
  const [grouping, setGrouping] = useState<CursorModelGrouping>("flat");
  const [settingsGroup, setSettingsGroup] = useState<CursorModelGroup | null>(null);
  const {
    testingModelHashes,
    modelTestResults,
    batchTesting,
    testModel,
    cancelModelTest,
    cancelAllModelTests,
    testAllModels,
  } = useModelConnectivityTests();

  const caReady = cursorHarness?.ca === "ready";
  const cursorTakenOver = cursorHarness?.settings_applied ?? false;
  const takeoverLabel = cursorTakenOver ? t("关闭接管Cursor") : t("开启接管Cursor");
  const testTargets = models.map((model) => ({ model_hash: model.model_hash, display_name: model.display_name }));
  const providerGroups = cursorModelGroups(models, "provider");
  const typeGroups = cursorModelGroups(models, "type");
  const canGroupByProvider = providerGroups.length > 1;
  const canGroupByType = typeGroups.length > 1;

  useEffect(() => {
    if ((grouping === "provider" && !canGroupByProvider) || (grouping === "type" && !canGroupByType)) {
      setGrouping("flat");
    }
  }, [canGroupByProvider, canGroupByType, grouping]);

  const initializeCa = async () => {
    const status = await appStore.initializeCursorCa();
    if (status?.ca === "untrusted" && status.ca_install_command) setCaCommand(status.ca_install_command);
  };
  const refreshCa = async () => {
    await appStore.refreshCursorHarness();
    if (appStore.getSnapshot().cursorHarness?.ca !== "ready") setWaitingForCaRefresh(false);
  };
  const openNew = () => {
    setEditing(null);
    setModelOptions([]);
    setDraft(emptyCursorModelDraft(models.length + 1));
  };
  const openEdit = (model: Model) => {
    setEditing(model);
    setModelOptions([model.model_id]);
    setDraft(draftFromModel(model));
  };
  const discover = async (): Promise<boolean> => {
    if (!draft) return false;
    setDiscovering(true);
    try {
      const custom_headers = parseHeaders(draft.customHeadersText);
      const result = await api.discoverModels({
        type: draft.model.type,
        base_url: draft.model.base_url.trim(),
        api_key: draft.model.api_key.trim(),
        custom_headers_enabled: draft.model.custom_headers_enabled,
        custom_headers,
      });
      setModelOptions([...new Set(result.models)]);
      return true;
    } catch (cause) {
      message(errorMessage(cause));
      return false;
    } finally {
      setDiscovering(false);
    }
  };
  const persist = async (): Promise<Model | null> => {
    if (!draft) return null;
    const input = draftInput(draft);
    if (editing) return appStore.updateCursorModel(editing.model_hash, input);
    return (await appStore.createModels([input]))?.[0] ?? null;
  };
  const save = async () => {
    try {
      if (await persist()) {
        setDraft(null);
        setEditing(null);
      }
    } catch (cause) {
      message(errorMessage(cause));
    }
  };
  const saveAndTest = async () => {
    setSavingAndTesting(true);
    let saved: Model | null = null;
    try {
      saved = await persist();
    } catch (cause) {
      message(errorMessage(cause));
    } finally {
      setSavingAndTesting(false);
    }
    if (!saved) return;
    setEditing(saved);
    await testModel(saved);
    appStore.bumpDataVersion();
  };
  const duplicateModel = async (model: Model) => {
    if (await appStore.createModels([duplicateModelInput(model, models)])) {
      message(t("模型已复制"));
    }
  };
  const reorderModels = useCallback(async (modelHashes: string[]) => {
    if (!await appStore.reorderCursorModels(modelHashes)) {
      message(appStore.getSnapshot().error || t("排序失败"));
    }
  }, [message]);

  const editorTestState = editing ? modelTestResults.get(editing.model_hash) : undefined;
  const editorTesting = Boolean(editing && testingModelHashes.has(editing.model_hash));
  const activeGroups = grouping === "provider" ? providerGroups : typeGroups;
  const estimatedModelHeight = grouping === "flat"
    ? Math.max(380, Math.ceil(models.length / 3) * 196)
    : Math.max(380, activeGroups.reduce((height, group) => height + 60 + group.models.length * 56, 0) + Math.max(0, activeGroups.length - 1) * 20);

  const content = (
    <CursorCaGate
      ca={cursorHarness?.ca}
      busy={cursorBusy}
      waitingForRefresh={waitingForCaRefresh}
      onInitialize={() => void initializeCa()}
      onRefresh={() => void refreshCa()}
    >
      <div className={styles.page}>
        <CursorModelGate ready={models.length > 0} busy={cursorBusy} onAdd={openNew}>
          <CursorModelCards
            models={models}
            grouping={grouping}
            disabled={cursorBusy}
            defaultModelId={defaultModelId}
            testingModelHashes={testingModelHashes}
            testResults={modelTestResults}
            onTest={(model) => void testModel(model)}
            onEdit={openEdit}
            onDuplicate={(model) => void duplicateModel(model)}
            onDelete={setDeleting}
            onSetDefault={(modelId) => void appStore.setDefaultModel(modelId)}
            onReorder={reorderModels}
            onGroupSettings={setSettingsGroup}
          />
        </CursorModelGate>
      </div>
    </CursorCaGate>
  );

  return <>
    <PageActions position="left">
      <div className={styles.takeoverActions}>
        <span className={styles.takeoverStatus}>{cursorTakenOver ? t("已接管") : t("未接管")}</span>
        <TooltipTrigger label={takeoverLabel}>
          <Switch
            checked={cursorTakenOver}
            disabled={cursorBusy || (!cursorTakenOver && !caReady)}
            label={takeoverLabel}
            onChange={(enabled) => {
              if (enabled) void appStore.setCursorEnabled(true);
              else setConfirmDisableTakeover(true);
            }}
          />
        </TooltipTrigger>
        {cursorTakenOver && <div className={styles.groupActions} role="group" aria-label={t("操作")}>
          <button type="button" disabled={cursorBusy} onClick={() => void appStore.restartCursor()}>{t("重启 Cursor")}</button>
        </div>}
        {testTargets.length > 0 && <div className={styles.groupActions} role="group" aria-label={t("操作")}>
          <button type="button" aria-pressed={grouping === "flat"} onClick={() => setGrouping("flat")}>{t("默认平铺")}</button>
          {canGroupByProvider && <button type="button" aria-pressed={grouping === "provider"} onClick={() => setGrouping("provider")}>{t("按供应商")}</button>}
          {canGroupByType && <button type="button" aria-pressed={grouping === "type"} onClick={() => setGrouping("type")}>{t("按类型")}</button>}
          <button type="button" disabled={cursorBusy || (!batchTesting && testingModelHashes.size > 0)} onClick={() => void (batchTesting ? cancelAllModelTests() : testAllModels(testTargets))}>{batchTesting ? t("取消全部测试") : t("一键测试")}</button>
        </div>}
      </div>
    </PageActions>
    <PageActions><TooltipTrigger label={caReady ? t("添加模型") : t("请先初始化 CA")}><button className={controls.iconButton} aria-label={t("添加模型")} disabled={!caReady || cursorBusy} onClick={openNew}><Icon icon={addIcon} size="1.1em" /></button></TooltipTrigger></PageActions>
    <PageContent title="Cursor" sections={[{ key: "cursor-settings", estimatedHeight: estimatedModelHeight, content }]} />
    <ConfirmDialog
      open={confirmDisableTakeover}
      title={t("关闭接管Cursor？")}
      cancelLabel={t("取消")}
      confirmLabel={t("关闭接管")}
      onCancel={() => setConfirmDisableTakeover(false)}
      onConfirm={() => {
        setConfirmDisableTakeover(false);
        void appStore.setCursorEnabled(false);
      }}
    >
      <p>{t("关闭后将移除 Cursor 本地代理配置。如果你需要登陆官方账号，通常不需要关闭操作，推荐直接登陆你的账号即可(byok模型与官方账号的模型已支持无缝衔接)，是否继续关闭并清理代理？")}</p>
    </ConfirmDialog>
    <Modal
      fullHeight
      open={draft !== null}
      title={editing ? t("编辑模型") : t("添加模型")}
      banner={draft && (editorTesting || editorTestState) ? <CursorModelTestResult state={editorTestState} testing={editorTesting} /> : undefined}
      busy={cursorBusy || savingAndTesting}
      onClose={() => { if (editing && editorTesting) void cancelModelTest(editing.model_hash); setDraft(null); setEditing(null); }}
      onSubmit={() => void save()}
      submitLabel={t("保存")}
      secondaryAction={<button type="button" className={controls.secondary} disabled={cursorBusy || savingAndTesting} onClick={() => void (editorTesting && editing ? cancelModelTest(editing.model_hash) : saveAndTest())}>{savingAndTesting ? t("处理中…") : editorTesting ? t("取消测试") : t("保存并测试")}</button>}
    >
      {draft && <CursorModelEditor draft={draft} modelOptions={modelOptions} discovering={discovering} onChange={setDraft} onDiscover={discover} />}
    </Modal>
    <CaInstallDialog
      command={caCommand}
      onClose={() => setCaCommand(null)}
      onOpenedTerminal={() => { setCaCommand(null); setWaitingForCaRefresh(true); }}
    />
    <GroupSettingsModal group={settingsGroup} disabled={cursorBusy} onClose={() => setSettingsGroup(null)} />
    <ConfirmDialog
      open={deleting !== null}
      title={t("删除模型")}
      cancelLabel={t("取消")}
      confirmLabel={t("删除")}
      onCancel={() => setDeleting(null)}
      onConfirm={() => { if (deleting) void appStore.deleteModel(deleting.model_hash); setDeleting(null); }}
    >
      <p>{t("确定删除这个模型吗？")}</p>
    </ConfirmDialog>
  </>;
}
