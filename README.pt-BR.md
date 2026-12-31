<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/header/graph.svg?title=Kwat%C3%AD&subtitle=Explorador+de+arquivos+desktop+em+Rust+e+GPUI&logo=rust&align=left&mode=dark" /><img alt="Kwatí" src="https://shieldcn.dev/header/graph.svg?title=Kwat%C3%AD&subtitle=Explorador+de+arquivos+desktop+em+Rust+e+GPUI&logo=rust&align=left&mode=light" /></picture>
</p>

<p align="center"><b>Português (BR)</b> · <a href="README.md">English</a></p>

<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/stars/BGLuis/kwati.svg?variant=secondary&size=sm&mode=dark" /><img alt="GitHub Stars" src="https://shieldcn.dev/github/stars/BGLuis/kwati.svg?variant=secondary&size=sm&mode=light" /></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/forks/BGLuis/kwati.svg?variant=secondary&size=sm&mode=dark" /><img alt="GitHub Forks" src="https://shieldcn.dev/github/forks/BGLuis/kwati.svg?variant=secondary&size=sm&mode=light" /></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/watchers/BGLuis/kwati.svg?variant=secondary&size=sm&mode=dark" /><img alt="Watchers" src="https://shieldcn.dev/github/watchers/BGLuis/kwati.svg?variant=secondary&size=sm&mode=light" /></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/contributors/BGLuis/kwati.svg?theme=emerald&size=sm&mode=dark" /><img alt="Contributors" src="https://shieldcn.dev/github/contributors/BGLuis/kwati.svg?theme=emerald&size=sm&mode=light" /></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/license/BGLuis/kwati.svg?variant=ghost&size=sm&mode=dark" /><img alt="License" src="https://shieldcn.dev/github/license/BGLuis/kwati.svg?variant=ghost&size=sm&mode=light" /></picture>
</p>

<p align="center">
  <img alt="Rust" src="https://shieldcn.dev/badge/Language-Rust-000000.svg?logo=rust&variant=branded&size=sm" />
  <img alt="GPUI" src="https://shieldcn.dev/badge/Framework-GPUI-084CCF.svg?logo=zedindustries&variant=branded&size=sm" />
  <img alt="Tokio" src="https://shieldcn.dev/badge/Runtime-Tokio-000000.svg?logo=tokio&variant=branded&size=sm" />
  <img alt="just" src="https://shieldcn.dev/badge/Tool-just-000000.svg?logo=just&variant=branded&size=sm" />
  <img alt="GitHub Actions" src="https://shieldcn.dev/badge/Tool-GitHub_Actions-2088FF.svg?logo=githubactions&variant=branded&size=sm" />
</p>

# 📖 Sobre

**Kwatí** é um explorador de arquivos desktop multiplataforma (Linux, Windows e macOS) desenvolvido em Rust com [GPUI](https://www.gpui.rs/), projetado com uma interface densa, focada em teclado e renderização acelerada por GPU.

O workspace é dividido em duas crates:

- **`kwati-core`** — operações de sistema de arquivos (copiar, mover, renomear, lixeira, exclusão permanente, pilha de desfazer), monitoramento de diretórios locais, busca fuzzy (`nucleo-matcher`), detecção de volumes e unidades, armazenamento de credenciais no keyring do sistema, backends remotos via **SFTP** (`russh` / `russh-sftp`), **SMB** (`smb`) e **FTP/FTPS** (`suppaftp`), além de geração limitada de miniaturas para imagens, SVGs (`resvg`) e PDFs (`hayro`).
- **`kwati-gui`** — interface desktop em GPUI com visualizações em lista, compacta e grade, painel de pré-visualização, barra lateral redimensionável para locais, favoritos, unidades e montagens de rede, arrastar e soltar, copiar e colar arquivos com outros aplicativos, progresso de transferências, temas claro e escuro integrados ao sistema e animações com curva spring.

# 📋 Motivo

foi criado como um testes e verificasao da dificuldade da manipulcacao de arquivos como um explorador

# 💻 Como iniciar

### Requisitos

- [Rust](https://www.rust-lang.org/tools/install) (edition 2021, Cargo)
- [just](https://just.systems/man/en/packages.html) (opcional, para atalhos de comandos do workspace)
- No Linux, bibliotecas de sistema exigidas pelo GPUI: `libxkbcommon-dev`, `libxkbcommon-x11-dev`, `libfontconfig1-dev` e `libvulkan-dev`

### Instalação

1. Clone o repositório:

   ```sh
   git clone https://github.com/BGLuis/kwati.git
   ```

2. Entre no diretório do projeto:

   ```sh
   cd kwati
   ```

3. Compile e execute em modo release:

   ```sh
   cargo run -p kwati-gui --bin kwati --locked --release
   ```

   Se tiver o `just` instalado, também é possível usar os atalhos do `justfile`:

   ```sh
   just run --release
   just test
   ```

### Nix

No Linux, o repositório também é um flake do [Nix](https://nixos.org/):

```sh
nix run github:BGLuis/kwati          # compila e executa
nix profile add github:BGLuis/kwati
nix develop                          # shell com o toolchain Rust e as bibliotecas do GPUI
```

O flake expõe `packages.<system>.kwati` e `overlays.default`. Fora do NixOS, se ele não encontrar o driver Vulkan do sistema, execute pelo [nixGL](https://github.com/nix-community/nixGL).

### Logs

O Kwatí grava avisos, erros e falhas somente em um arquivo no seu computador:

- **Linux:** `~/.local/state/kwati/kwati.log`
- **macOS:** `~/Library/Application Support/kwati/kwati.log`
- **Windows:** `%LOCALAPPDATA%\kwati\kwati.log`

Ao chegar a cerca de 1 MiB, o arquivo vira `kwati.log.old` e substitui o anterior. Defina `RUST_LOG` (por exemplo, `RUST_LOG=debug`) para mudar o que é registrado. O log pode conter caminhos de arquivos e nomes de servidores, então revise-o antes de anexá-lo a uma issue.

Para relatar um bug, use **Relatar problema** na janela de configurações: ele salva o `kwati-report.txt` ao lado do log, com a versão, o sistema e o fim do log, e abre o formulário da issue. A sua pasta pessoal, o seu usuário e os nomes dos servidores salvos são ocultados nele, e nada é enviado automaticamente. Se nenhuma janela abrir, `kwati --diagnostics` mostra o mesmo relatório.

# 🤝 Contribuidores

<a href="https://github.com/BGLuis/kwati/graphs/contributors">
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/contributors/BGLuis/kwati.svg?title=false&preset=transparent&border=false&mode=dark" /><img alt="Contribuidores" src="https://shieldcn.dev/contributors/BGLuis/kwati.svg?title=false&preset=transparent&border=false&mode=light" /></picture>
</a>

# 📄 Licença

Distribuído sob a licença [MIT](LICENSE).
