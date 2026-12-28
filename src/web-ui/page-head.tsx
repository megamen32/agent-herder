import * as React from "react";
import { SECTIONS, type SectionId } from "./sections.js";

/** Заголовок экрана: одинаковый на всех страницах. Свои title и lead нужны только вложенным экранам. */
export function PageHead({ section, title, lead, children }: { section?: SectionId; title?: string; lead?: React.ReactNode; children?: React.ReactNode }) {
  const own = section && SECTIONS[section];
  const text = lead ?? own?.lead;
  return <header className="page-head">
    <div><h1>{title ?? own?.label}</h1>{text && <p>{text}</p>}</div>
    {children && <div className="page-actions">{children}</div>}
  </header>;
}

/** Экран раздела: своя прокрутка, общая ширина и заголовок. */
export function PageFrame({ section, label, children }: { section?: SectionId; label?: string; children: React.ReactNode }) {
  return <section className={`page-scroll${section ? ` page-${section}` : ""}`} aria-label={label ?? (section && SECTIONS[section].label)}>
    <div className="page">{section && <PageHead section={section} />}{children}</div>
  </section>;
}
