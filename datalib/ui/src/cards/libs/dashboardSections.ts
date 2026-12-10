// The Dashboard, and its sections, each a card of its own that the
// Dashboard stacks one above the other: the sync bar, what needs the
// person, the library's size, each source's state, and the newest
// documents. They share one look (dashboardCard.css) and one way
// of loading (useDashboard.ts).
import type { Component } from "vue";
import DashboardSection from "../DashboardSection.ce.vue";
import DashboardSyncBar from "../DashboardSyncBar.ce.vue";
import DashboardNeedsYou from "../DashboardNeedsYou.ce.vue";
import DashboardLibrary from "../DashboardLibrary.ce.vue";
import DashboardSources from "../DashboardSources.ce.vue";
import DashboardActivity from "../DashboardActivity.ce.vue";
import dashboardCss from "../dashboardCard.css?inline";
import chipCss from "../chip.css?inline";
import ChipMenu from "../ChipMenu.ce.vue";
import EntityChip from "../EntityChip.ce.vue";
import { BUILTIN_META } from "../catalog";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";

// A section's card is titled as the catalog names it ("Dashboard: …"),
// which is what its tab reads when it is opened on its own.
function section(
  component: Component,
  title: string,
  opts: { recent?: boolean; flush?: boolean } = {},
): CardRender {
  return vueCard(
    DashboardSection,
    { section: component, title, ...opts },
    { styleSources: [dashboardCss, chipCss, EntityChip, ChipMenu] },
  );
}

export function syncStatusView(): CardRender {
  return section(DashboardSyncBar, BUILTIN_META.syncStatusView.title, { flush: true });
}

export function needsYouView(): CardRender {
  return section(DashboardNeedsYou, BUILTIN_META.needsYouView.title);
}

export function libraryView(): CardRender {
  return section(DashboardLibrary, BUILTIN_META.libraryView.title);
}

export function sourcesOverviewView(): CardRender {
  return section(DashboardSources, BUILTIN_META.sourcesOverviewView.title);
}

export function latestActivityView(): CardRender {
  return section(DashboardActivity, BUILTIN_META.latestActivityView.title, { recent: true });
}

const SECTIONS = {
  syncStatusView,
  needsYouView,
  libraryView,
  sourcesOverviewView,
  latestActivityView,
};

const PAGE_CSS = `
:host { display: block; height: 100%; position: relative; }
.dashboard { position: absolute; inset: 0; overflow: auto; }
`;

/// The sections one above the other, each as tall as what it holds
/// (vueCard's `data-natural`), in a page that scrolls.
export function dashboardView(): CardRender {
  return (root, ctx) => {
    ctx.setTitle(BUILTIN_META.dashboardView.title);
    const style = document.createElement("style");
    style.textContent = PAGE_CSS;
    const page = document.createElement("div");
    page.className = "dashboard";
    root.append(style, page);
    const teardowns = Object.entries(SECTIONS).map(([type, make]) => {
      const host = document.createElement("div");
      host.dataset.natural = "";
      page.appendChild(host);
      return make()(host.attachShadow({ mode: "open" }), {
        ...ctx,
        cardId: `${ctx.cardId}:${type}`,
        cardType: type,
        initialState: "",
        setTitle: () => {},
        setHelp: () => {},
        host: { ...ctx.host, setState: () => {}, setSource: () => {} },
      });
    });
    return () => teardowns.forEach((down) => down());
  };
}
