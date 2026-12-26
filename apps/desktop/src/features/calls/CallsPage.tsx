import { CallTable } from "./CallTable";
import { useCalls } from "./useCalls";
import { PageContent } from "../../shell/layout/PageContent";
import { appStore } from "../../shared/store/appStore";
import styles from "./CallsPage.module.scss";

export function CallsPage() {
  const { calls } = useCalls();

  const content = <div className={styles.page}><CallTable calls={calls} onDetails={(call) => void appStore.openCallDetails(call.call_id)} /></div>;
  return <PageContent fixed title={t("调用")} contentClassName={styles.pageContent} sections={[{ key: "calls", estimatedHeight: 720, content }]} />;
}
