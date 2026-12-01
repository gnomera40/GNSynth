import React, { Component, ErrorInfo, ReactNode } from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./style.css";
import "./themes.css";

type BoundaryState = { hasError: boolean; message: string };

class AppErrorBoundary extends Component<{ children: ReactNode }, BoundaryState> {
  state: BoundaryState = { hasError: false, message: "" };

  static getDerivedStateFromError(error: Error): BoundaryState {
    return { hasError: true, message: error?.message || "Unknown interface error" };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("Pixel Synth interface render error:", error, info.componentStack);
  }

  render() {
    if (this.state.hasError) {
      return (
        <main style={{ minHeight: "100vh", padding: 32, background: "#090d13", color: "#edf2f7", fontFamily: '"Inter", "Segoe UI", sans-serif' }}>
          <h1 style={{ color: "#ed8627" }}>PIXEL SYNTH INTERFACE ERROR</h1>
          <p>The interface encountered a rendering problem. Your audio engine and saved library data have not been intentionally reset.</p>
          <pre style={{ whiteSpace: "pre-wrap", padding: 16, background: "#151d28", border: "1px solid #39495c", borderRadius: 8 }}>{this.state.message}</pre>
          <button onClick={() => window.location.reload()} style={{ padding: "10px 16px", cursor: "pointer" }}>RELOAD INTERFACE</button>
        </main>
      );
    }
    return this.props.children;
  }
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <AppErrorBoundary>
      <App />
    </AppErrorBoundary>
  </React.StrictMode>
);
