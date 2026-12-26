// Starts the Xero language server (`xeroc lsp`) for .xr files.

const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

function activate(context) {
  const command = vscode.workspace.getConfiguration("xero").get("serverPath") || "xeroc";
  const server = { command, args: ["lsp"] };
  client = new LanguageClient(
    "xero",
    "Xero",
    { run: server, debug: server },
    { documentSelector: [{ scheme: "file", language: "xero" }] }
  );
  client.start().catch((e) => {
    vscode.window.showErrorMessage(
      `Could not start the Xero language server (\`${command} lsp\`): ${e.message}. ` +
        "Install xeroc or set `xero.serverPath`."
    );
  });
  context.subscriptions.push({ dispose: () => client && client.stop() });
}

function deactivate() {
  return client ? client.stop() : undefined;
}

module.exports = { activate, deactivate };
