import { resourceFileUrl } from "@/services/api/resources";

const state = window as typeof window & { resourceHotUpdates?: number; resourceHotUrl?: string };
state.resourceHotUpdates = (state.resourceHotUpdates || 0) + 1;
state.resourceHotUrl = resourceFileUrl("hot-probe");
if (import.meta.hot) import.meta.hot.accept();
