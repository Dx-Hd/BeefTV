import { App } from "antd";
import { createRoot } from "react-dom/client";
import { TranscriptionPointRatesSection } from "@/pages/settings/transcription-point-rates";

createRoot(document.getElementById("root")!).render(<App><TranscriptionPointRatesSection /></App>);
