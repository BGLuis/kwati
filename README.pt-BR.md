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

# 🎨 Temas de cores

Um tema é um arquivo na pasta `themes`, ao lado de `settings.toml` (no Linux, `~/.config/kwati/themes/`). O nome do arquivo é o id do tema, então compartilhar um tema é copiar o arquivo. O Kwatí apenas lê essa pasta.

```toml
# themes/blunt-block.toml
version = 1
name = "Blunt block"

[dark]
bg = "#0C0C0D"
surface = "#111113"
text = "#E6E3DC"
accent = "#FF5A1F"
on-accent = "#0C0C0D"
```

- O arquivo tem uma tabela `[light]`, uma `[dark]` ou as duas. Com apenas uma, ela vale nos dois modos.
- As chaves são os tokens de cor do [DESIGN.md](DESIGN.md#colour), e cada cor é `#RRGGBB`.
- Um token omitido mantém o valor embutido daquele modo. Por isso um arquivo pequeno mistura suas cores com os menus, bordas e seleção embutidos, o que pode parecer inacabado ou ficar abaixo do contraste de 4,5:1 do texto. O Kwatí carrega o tema e avisa.
- `name` é opcional. `system`, `light`, `dark` e `kwati` não podem ser nomes de arquivo, e cada arquivo tem no máximo 64 KiB. Só os 100 primeiros arquivos são listados.

Escolha o tema na tela de configurações (`Tema de cores`) ou em `settings.toml`:

```toml
[theme]
name = "blunt-block"   # padrão: "kwati", o tema embutido
mode = "system"        # "system" (padrão), "light" ou "dark"
```

Uma string é um atalho: `theme = "dark"` é o tema embutido no modo escuro, e `theme = "blunt-block"` é esse tema seguindo o sistema. Arquivos adicionados ou editados com o Kwatí aberto são relidos quando a tela de configurações é aberta.

Um tema também pode escolher os ícones, para que cores e ícones mudem juntos:

```toml
# no nível de cima, ou dentro de [light] e [dark] para temas de ícones com duas versões
icons = { theme = "Papirus" }
```

- `icons` aceita `{ theme = "..." }`, `"theme:..."`, `"built-in"` ou `{ set = "..." }`, o nome da pasta de um dos seus [conjuntos de ícones](#-seus-próprios-ícones). O tema é o nome de um tema de ícones instalado ou o caminho absoluto de uma pasta com `index.theme`; caminhos relativos e `~` não são expandidos. Um tema de ícones não instalado mantém os ícones embutidos, com um aviso.
- `icons` em `[light]` ou `[dark]` vence o do nível de cima. Um arquivo só com `icons` no nível de cima é um tema válido com as cores embutidas.
- Suas escolhas em `icons.toml` vencem o tema: por extensão, depois por tipo, depois por grupo, depois `base`. Um tema de ícones do tema de cores só aparece enquanto não há `base`, que é a opção `Do tema` da tela de configurações. Um conjunto preenche o que suas escolhas e o conjunto em uso deixam em aberto.
- **Se o seu `icons.toml` já tem `base = "built-in"`**, que o Kwatí escrevia por conta própria, ele mantém os ícones embutidos. Escolha `Do tema` uma vez ou apague a linha.

# 🖼 Seus próprios ícones

Em **Configurações → Ícones** você pode adicionar arquivos PNG e SVG a **Meus ícones** e usá-los em um grupo, um tipo ou uma extensão, como `.blend` ou `.tar.gz`. O Kwatí guarda uma cópia em `<pasta de configuração>/kwati/icons/library/`, então o original pode ser movido ou apagado. São aceitos arquivos de até 4 MiB, guardados como PNG de no máximo 256 px; um `*-symbolic.svg` continua sendo SVG e assume a cor da interface.

As escolhas são gravadas em `icons.toml`:

```toml
# set = "trabalho"      # o conjunto em uso
[extensions]
".tar.gz" = { image = "/caminho/para/arquivo.png" }

[types]
file-pdf = { image = "/caminho/para/pdf.png" }
```

- A extensão mais longa vence, sem diferenciar maiúsculas: `backup.tar.gz` usa `tar.gz` se houver, senão `gz`. Um arquivo como `.env` não tem extensão.

## Conjuntos de ícones

Um conjunto é uma pasta `<pasta de configuração>/kwati/icons/<nome>/` com um `set.toml` e, se quiser, suas imagens. O `set.toml` tem um `name` e as mesmas chaves de `icons.toml`: `base`, `[extensions]`, `[types]`, `[groups]` e as cores deles. Os caminhos das imagens são relativos à pasta e não podem sair dela; as imagens têm no máximo 512 px. Copie a pasta para compartilhar o conjunto.

`Salvar como conjunto` grava suas escolhas como um conjunto novo, e `Carregar` copia um conjunto de volta para as suas escolhas. `Usar` mantém as suas escolhas e desenha o conjunto abaixo delas.

Um ícone é procurado nas suas escolhas, depois no conjunto em uso, depois no que o tema de cores oferece e por fim nos ícones embutidos. Cada um responde por completo (extensão, tipo, grupo, base) antes do próximo, então o seu `base` esconde um ícone específico de um conjunto.

Presets salvos por uma versão anterior viram conjuntos na primeira vez em que o Kwatí abre. O arquivo antigo é guardado como `icons.toml.bak`, e versões anteriores deixam de ver os presets.

# 🤝 Contribuidores

<a href="https://github.com/BGLuis/kwati/graphs/contributors">
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/contributors/BGLuis/kwati.svg?title=false&preset=transparent&border=false&mode=dark" /><img alt="Contribuidores" src="https://shieldcn.dev/contributors/BGLuis/kwati.svg?title=false&preset=transparent&border=false&mode=light" /></picture>
</a>

# 📄 Licença

Distribuído sob a licença [MIT](LICENSE).
