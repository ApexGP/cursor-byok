import { PageContent } from "../../shell/layout/PageContent";
import { AppLifecycleSettingsCard } from "./AppLifecycleSettingsCard";
import { CommitSettingsCard } from "./CommitSettingsCard";
import { LanguageSettingsCard } from "./LanguageSettingsCard";
import { ObservabilitySettingsCard } from "./ObservabilitySettingsCard";
import { PortSettingsCard } from "./PortSettingsCard";
import { PricingSettingsCard } from "./PricingSettingsCard";
import { ProxySettingsCard } from "./ProxySettingsCard";
import { StorageSettingsCard } from "./StorageSettingsCard";
import { TabSettingsCard } from "./TabSettingsCard";
import { ThemeSettingsCard } from "./ThemeSettingsCard";
import styles from "./SettingsPage.module.scss";

export function SettingsPage() {
  const content = (
    <div className={styles.page}>
      <ObservabilitySettingsCard />
      <PortSettingsCard />
      <ProxySettingsCard />
      <TabSettingsCard />
      <CommitSettingsCard />
      <PricingSettingsCard />
      <AppLifecycleSettingsCard />
      <LanguageSettingsCard />
      <ThemeSettingsCard />
      <StorageSettingsCard />
    </div>
  );
  return <PageContent title={t("设置")} sections={[{ key: "settings", estimatedHeight: 1200, content }]} />;
}
