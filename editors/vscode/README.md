# Xero for Visual Studio Code

Syntax highlighting for `.xr` files, and, through the language server built
into the compiler (`xeroc lsp`):

- diagnostics from the real compiler front end (parser, type checker, borrow
  checker) as you type, in every file of a project;
- go to definition (also into the standard library);
- hover: the type of a variable or expression, a declaration's signature
  and its `///` doc comment;
- completion: names in scope, and after `x.` the fields and methods of `x`
  (or the items of a module, the variants of an enum);
- the outline (document symbols);
- Format Document (`xeroc fmt`).

The server never fetches dependencies or writes `xero.lock`: run
`xeroc build` once in a project with git dependencies (until then it says
so in `xero.toml`).

## Install locally

The extension needs VS Code 1.82 or newer.

1. Install `xeroc` and make sure it is on your `PATH` (`xeroc --version`), or
   set the setting `xero.serverPath` to its full path.
2. Install the extension's one dependency (needs Node.js and npm):

   ```sh
   cd editors/vscode
   npm install
   ```

3. Either link the folder into VS Code's extensions directory and restart
   VS Code:

   ```sh
   ln -s "$PWD" ~/.vscode/extensions/xero      # Windows: mklink /D
   ```

   or package it and install the package:

   ```sh
   npx @vscode/vsce package                     # makes xero-0.1.0.vsix
   code --install-extension xero-0.1.0.vsix
   ```

   (`vsce package` needs the `npm install` above; `package.json` has the
   repository and `LICENSE` is here, so it asks no questions.)

   To try it without installing, open this folder in VS Code and press F5
   (Run Extension): a second window opens with the extension loaded.

Open a `.xr` file or a project (a folder with `xero.toml`). The server's
log is in the Output panel, under "Xero".

## Other editors

Any editor with LSP support can run `xeroc lsp` (it speaks the protocol on
stdin/stdout) for files with the `.xr` extension. For example, Neovim:

```lua
vim.filetype.add({ extension = { xr = "xero" } })
vim.api.nvim_create_autocmd("FileType", {
  pattern = "xero",
  callback = function()
    vim.lsp.start({ name = "xeroc", cmd = { "xeroc", "lsp" },
      root_dir = vim.fs.root(0, { "xero.toml", ".git" }) })
  end,
})
```
