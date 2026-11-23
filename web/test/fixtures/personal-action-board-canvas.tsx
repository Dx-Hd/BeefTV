import React from "react";
import { createRoot } from "react-dom/client";
import { App } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter, Route, Routes } from "react-router";
import { applyUserSession } from "@/lib/user-session";
import { openLocalCanvasProjectFromBackend } from "@/services/local-workspace-repository";
import { createModelChannel, defaultConfig, encodeChannelModel, useConfigStore } from "@/stores/use-config-store";
import CanvasPage from "@/pages/canvas/project";
import "@/styles/globals.css";

await applyUserSession({
    contractVersion: 1,
    profile: "local",
    capabilities: { localAssets: true, providerCalls: true },
    user: { id: "personal-fixture", username: "fixture", displayName: "Fixture", role: "user", status: "active" },
    workspace: { id: "personal-fixture", name: "Fixture", owner: "local", storage: "sqlite" },
    storageMode: "local",
}, { persistScope: false });
const channel = createModelChannel({ id: "fixture", name: "Fixture", baseUrl: `${location.origin}/fake-provider`, apiKey: "fixture-only", models: ["image"] });
const model = encodeChannelModel(channel.id, "image");
useConfigStore.getState().replaceConfig({ ...defaultConfig, channels: [channel], model, imageModel: model, models: [model], imageModels: [model] });
await openLocalCanvasProjectFromBackend("personal-canvas");
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById("root")!).render(
    <App><QueryClientProvider client={client}><MemoryRouter initialEntries={["/canvas/personal-canvas"]}>
        <Routes><Route path="/canvas/:id" element={<div className="app-user-workspace app-spatial-workspace h-dvh overflow-hidden"><CanvasPage /></div>} /></Routes>
    </MemoryRouter></QueryClientProvider></App>,
);
