# Modesty for Excel

A side panel for Excel on Windows. You ask Modesty for something and she edits the open workbook.

- `manifest.xml` tells Excel about the button "Open Modesty" on the Home tab.
- `taskpane.*` is the panel itself.
- `broker/server.mjs` is a small local service on `https://localhost:8788`. It serves the panel and
  passes each request to Modesty at `http://127.0.0.1:8790/api/excel/ingest`.
- `start.ps1` starts that service with this PC's gateway token and certificate.

Every answer comes from Modesty. When she cannot be reached, the panel says so and changes nothing.

The first time, open it with Home > Add-ins > Modesty for Excel. After that the button is on the
Home tab.

## Install

Run `install.ps1 -NodeExe <path of node.exe>` in an administrator PowerShell of the person who uses the
PC. It copies the panel to `%LOCALAPPDATA%\Modesty\excel-panel`, makes a certificate that is valid for
`localhost` on this PC only, starts the service with the PC (task "Modesty Excel Bridge") and adds
the panel to Excel. Run it again to update. It stops when another program uses port 8788.

Never copy the certificate or its key to another PC. Node must be version 20 or newer; the panel
keeps its own copy.

## Limits today

Modesty answers with her own voice and memory, and each workbook has one saved chat in her app,
named "Excel: <file name>". It keeps your question, her answer and which cells she changed, not the
sheet itself. She has no tools here: she cannot run commands or open other files from Excel.

## Origin

Started from the MIT-licensed Hermes Excel Sidecar. Its licence is in `LICENSE`.

Test: `node --test broker/server.test.mjs`
