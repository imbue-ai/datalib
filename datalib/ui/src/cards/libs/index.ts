import type { ViewLibs } from "../types";
import { gridView, searchView } from "./gridView";
import { documentView } from "./documentView";
import { documentPickerView } from "./documentPickerView";
import { galleryView } from "./galleryView";
import { agentSeedView } from "./agentSeedView";
import { aliasView } from "./aliasView";
import { dactalView } from "./dactalView";
import { perseusView } from "./perseusView";
import { sourceDagView } from "./sourceDagView";
import { tableView } from "./tableView";
import { sourcesView } from "./sourcesView";
import { configView } from "./configView";
import { logView } from "./logView";
import { logLineView } from "./logLineView";
import { historyView } from "./historyView";
import { umapView } from "./umapView";
import { placesView } from "./placesView";
import { syncDashboardView } from "./syncDashboardView";
import { sourceView } from "./sourceView";
import {
  latestActivityView,
  libraryView,
  needsYouView,
  sourcesOverviewView,
  syncStatusView,
  dashboardView,
} from "./dashboardSections";
import { personView } from "./personView";
import { contactsView } from "./contactsView";
import { annotationsView } from "./annotationsView";
import { timeSeriesView } from "./timeSeriesView";
import { libraryTreeView } from "./libraryTreeView";
import { nodeView } from "./nodeView";

// The names in scope when card source is evaluated (cardSource.ts).
export const viewLibs: ViewLibs = {
  dashboardView,
  syncStatusView,
  needsYouView,
  libraryView,
  sourcesOverviewView,
  latestActivityView,
  searchView,
  gridView,
  documentView,
  documentPickerView,
  galleryView,
  agentSeedView,
  aliasView,
  dactalView,
  perseusView,
  sourceDagView,
  tableView,
  sourcesView,
  configView,
  logView,
  logLineView,
  historyView,
  umapView,
  placesView,
  syncDashboardView,
  sourceView,
  personView,
  contactsView,
  annotationsView,
  timeSeriesView,
  libraryTreeView,
  nodeView,
};
