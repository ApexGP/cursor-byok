import type { ReactNode } from "react";
import { ScrollArea } from "../../shared/scrollable/ScrollArea";
import styles from "./VirtualPage.module.scss";

export type VirtualPageSection = {
  key: string;
  estimatedHeight?: number;
  content: ReactNode;
};

export function VirtualPage({ title, sections, className, contentClassName }: { title?: ReactNode; sections: VirtualPageSection[]; className?: string; contentClassName?: string }) {
  return <ScrollArea
    scrollbarSize={7}
    scrollbarInsetTop="var(--app-content-top)"
    className={[styles.root, "scroll-shadow-top", className].filter(Boolean).join(" ")}
    contentClassName={[styles.content, contentClassName].filter(Boolean).join(" ")}
  >
    {sections.map((section, index) => <section className={styles.section} key={section.key}>
      {index === 0 && title != null && <div className={styles.title}>{title}</div>}
      {section.content}
    </section>)}
  </ScrollArea>;
}
