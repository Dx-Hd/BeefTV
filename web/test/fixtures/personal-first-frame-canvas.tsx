import React from "react";
import { createRoot } from "react-dom/client";
import { App } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter, Route, Routes } from "react-router";
import { applyUserSession } from "@/lib/user-session";
import { defaultModelCapabilityConfig } from "@/lib/model-capabilities";
import { openLocalCanvasProjectFromBackend } from "@/services/local-workspace-repository";
import { createModelChannel, defaultConfig, encodeChannelModel, useConfigStore } from "@/stores/use-config-store";
import CanvasPage from "@/pages/canvas/project";
import "@/styles/globals.css";

await applyUserSession({
    contractVersion: 1, profile: "local", capabilities: { localAssets: true, providerCalls: true },
    user: { id: "personal-first-frame", username: "fixture", displayName: "Fixture", role: "user", status: "active" },
    workspace: { id: "personal-first-frame", name: "Fixture", owner: "local", storage: "sqlite" }, storageMode: "local",
}, { persistScope: false });
const capabilityConfig = defaultModelCapabilityConfig("newapi-channel-2", "fixture-video");
capabilityConfig.video!.operations = ["text_to_video", "image_to_video"];
const channel = createModelChannel({ id: "fixture", name: "Fixture", baseUrl: `${location.origin}/fake-provider`, apiKey: "fixture-only", interfaceType: "newapi-channel-2", models: ["fixture-video"], modelProfiles: [{ model: "fixture-video", protocol: "newapi-channel-2", capabilityConfig }] });
const model = encodeChannelModel(channel.id, "fixture-video");
useConfigStore.getState().replaceConfig({ ...defaultConfig, channels: [channel], model, videoModel: model, models: [model], videoModels: [model], videoSeconds: "6", size: "16:9" });
await openLocalCanvasProjectFromBackend("personal-video");
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById("root")!).render(
    <App><QueryClientProvider client={client}><MemoryRouter initialEntries={["/canvas/personal-video"]}>
        <Routes><Route path="/canvas/:id" element={<div className="app-user-workspace app-spatial-workspace h-dvh overflow-hidden"><CanvasPage /></div>} /></Routes>
    </MemoryRouter></QueryClientProvider></App>,
);
