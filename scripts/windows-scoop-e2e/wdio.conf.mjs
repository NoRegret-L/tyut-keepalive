const application = process.env.TYUT_E2E_APP;

if (!application) {
  throw new Error("TYUT_E2E_APP must point to the installed Scoop GUI executable");
}

export const config = {
  runner: "local",
  specs: ["./lifecycle.spec.mjs"],
  maxInstances: 1,
  capabilities: [
    {
      browserName: "tauri",
      unhandledPromptBehavior: "ignore",
      "tauri:options": { application }
    }
  ],
  services: [
    [
      "@wdio/tauri-service",
      {
        appBinaryPath: application,
        driverProvider: "external",
        autoInstallTauriDriver: true,
        autoDownloadEdgeDriver: true,
        captureBackendLogs: true,
        logLevel: "info"
      }
    ]
  ],
  framework: "mocha",
  reporters: ["spec"],
  outputDir: process.env.TYUT_E2E_LOG_DIR || "./logs",
  mochaOpts: {
    ui: "bdd",
    timeout: 120000
  },
  logLevel: "info",
  waitforTimeout: 30000,
  connectionRetryTimeout: 90000,
  connectionRetryCount: 1
};
