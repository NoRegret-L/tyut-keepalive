describe("TYUT Keepalive Windows Scoop lifecycle", () => {
  it("enables autostart and starts the signed Scoop update", async () => {
    const expected = process.env.TYUT_E2E_EXPECTED_UPDATE;
    const parts = (expected || "").split(".");
    if (parts.length !== 3 || parts.some((part) => !part || [...part].some((char) => char < "0" || char > "9"))) {
      throw new Error("TYUT_E2E_EXPECTED_UPDATE must be a stable semantic version");
    }

    await browser.waitUntil(
      async () => await $("#state").isExisting(),
      { timeout: 30000, timeoutMsg: "Tauri GUI did not render its main window" }
    );

    await $('button[data-page="settings"]').click();
    const autostart = $("#autostart");
    await autostart.waitForEnabled({ timeout: 30000 });
    if (!(await autostart.isSelected())) {
      await autostart.click();
    }
    await browser.waitUntil(
      async () => (await $("#autostartText").getText()).includes("已开启"),
      { timeout: 15000, timeoutMsg: "GUI did not enable Windows autostart" }
    );

    await $('button[data-page="about"]').click();
    const check = $("#checkUpdate");
    await check.waitForEnabled({ timeout: 30000 });
    await check.click();

    await browser.waitUntil(
      async () => (await $("#updateStatus").getText()).includes("发现新版 v" + expected),
      { timeout: 30000, timeoutMsg: "GUI did not discover signed update " + expected }
    );
    const install = $("#installUpdate");
    await install.waitForEnabled({ timeout: 15000 });
    if (process.env.TYUT_E2E_SCREENSHOT) {
      await browser.saveScreenshot(process.env.TYUT_E2E_SCREENSHOT);
    }

    try {
      await install.click();
    } catch (error) {
      if (!String(error).toLowerCase().includes("alert")) throw error;
    }
    await browser.waitUntil(
      async () => {
        try {
          return (await browser.getAlertText()).includes(expected);
        } catch {
          return false;
        }
      },
      { timeout: 15000, timeoutMsg: "GUI did not request confirmation before updating" }
    );
    try {
      await browser.acceptAlert();
    } catch (error) {
      // The update deliberately closes the GUI; the host-side lifecycle assertions
      // determine whether the confirmation actually started the update.
      console.log("WebDriver session ended as the GUI exited: " + error);
    }
    console.log("Accepted real GUI Scoop update to " + expected);
  });
});
