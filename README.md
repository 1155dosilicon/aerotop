<div align="center">

<img src="assets/aerotop.svg" alt="" width="96">

# 🫧 AeroTop

**Monitor do sistema para o terminal, com visual Frutiger Aero / Windows 7, escrito em Rust.**

CPU, memória, zram, GPU, processos, disco e rede no mesmo programa, gastando menos de 1,5% de um núcleo.

[**🌐 Página do projeto**](https://1155dosilicon.github.io/aerotop/) · [**⬇️ Baixar**](https://github.com/1155dosilicon/aerotop/releases/latest)

<img src="docs/img/aba1.png" alt="Aba CPU e Memória" width="760">

</div>

---

## ✨ O que ele mostra

| Aba | Conteúdo |
|---|---|
| **1 · CPU e Memória** | Uso total da CPU com histórico e um medidor por núcleo no estilo do Windows 7 (com muitos núcleos, uma grade compacta), clock, temperatura geral e por núcleo, carga média, pressão, processos e threads. Uso da RAM com histórico, faixa de memória em uso, cache e livre, tipo e velocidade dos pentes, e o zram (quanto guarda, quanto ocupa e a taxa de compressão). |
| **2 · GPU** | Histórico de uso e de VRAM, temperatura, clocks, tensão, consumo em watts, ventoinha, link PCIe, decodificação e codificação de vídeo. Feito para placas **AMD** (driver `amdgpu`). |
| **3 · Processos** | Resumo de CPU, memória, GPU, disco e rede, mais a lista de processos com CPU, memória, disco, GPU, prioridade e threads. O fundo das células clareia com o uso e as bolinhas mostram: 🟢 ativo · ⚪ segundo plano · 🔴 pesado. Os detalhes do processo escolhido (comando, pai, início, swap, lido e gravado) ficam embaixo. |
| **4 · Disco e Rede** | Tempo ativo do disco mais ocupado com histórico e uma linha por disco (modelo, tipo, onde está montado, leitura, gravação e espaço). Rede: recebendo e enviando com histórico, nome e sinal do Wi-Fi, velocidade, endereço e totais. |

Os históricos são guardados desde que o programa abre, seja qual for a aba na tela. O que não dá para ler aparece como `--`: por exemplo, o disco e a GPU de processos de outro usuário.

<p align="center">
  <img src="docs/img/aba2.png" alt="Aba GPU" width="49%">
  <img src="docs/img/aba3.png" alt="Aba Processos" width="49%">
</p>
<p align="center">
  <img src="docs/img/aba4.png" alt="Aba Disco e Rede" width="49%">
</p>

## ⌨️ Teclas

| Tecla | Ação |
|---|---|
| `1` `2` `3` `4` | Troca de aba |
| `?` | Mostra a ajuda: teclas e o que cada cor quer dizer |
| `/` | Busca um processo pelo nome (`Enter` mantém o filtro, `Esc` limpa) |
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | Anda pela lista |
| `o` / `O` | Ordena por outra coluna / inverte a ordem |
| `Enter` | Mostra ou esconde os detalhes do processo |
| `k` | Encerra o processo selecionado (pede confirmação; se ele não sair em 3 s, oferece forçar) |
| `+` / `-` | Aumenta ou diminui a prioridade (pede a senha quando precisa) |
| `t` | Mostra ou esconde as threads do kernel |
| `q` | Sai |

Da busca até as threads do kernel, as teclas valem na aba Processos. Também dá pra usar o mouse: clique nas abas, nos títulos das colunas (para ordenar) e nos processos, e use a rodinha na lista.

## ⬇️ Instalação

### Jeito fácil (recomendado)

Um comando instala o programa, o ícone e o atalho no menu (Sistema → AeroTop), tudo dentro da sua pasta pessoal, sem precisar de `sudo`:

```bash
curl -fsSL https://raw.githubusercontent.com/1155dosilicon/aerotop/main/install.sh | sh
```

Se você tiver o Rust instalado, ele compila; se não, baixa o programa pronto. No XFCE, GNOME e MATE o atalho já abre o terminal no tamanho ideal (120×40).

Depois é só abrir pelo menu ou digitar `aerotop` no terminal.

### Pelo código-fonte

Precisa do Rust 1.88 ou mais novo ([rustup.rs](https://rustup.rs)):

```bash
git clone https://github.com/1155dosilicon/aerotop
cd aerotop
./install.sh
```

### Só o programa, sem atalho

Para quem prefere fazer tudo à mão (qualquer Linux de 64 bits x86_64: o programa pronto é estático, não depende da versão da `glibc`):

```bash
wget https://github.com/1155dosilicon/aerotop/releases/latest/download/aerotop
chmod +x aerotop
mkdir -p ~/.local/bin && mv aerotop ~/.local/bin/
aerotop
```

### O que é instalado e onde

| Arquivo | Local |
|---|---|
| Programa | `~/.local/bin/aerotop` |
| Atalho do menu | `~/.local/share/applications/aerotop.desktop` |
| Ícone | `~/.local/share/icons/hicolor/*/apps/aerotop.*` |

> **`aerotop: comando não encontrado`?** A pasta `~/.local/bin` não está no seu PATH. Adicione `export PATH="$HOME/.local/bin:$PATH"` ao final do `~/.bashrc` e abra um terminal novo.
>
> **O atalho não apareceu no menu?** Saia e entre de novo na sessão (no XFCE também dá para rodar `xfce4-panel -r`).

### Desinstalar

```bash
curl -fsSL https://raw.githubusercontent.com/1155dosilicon/aerotop/main/install.sh | sh -s -- --uninstall
```

Ou, de dentro da pasta do código: `./install.sh --uninstall`.

### Extras opcionais

Sem eles o AeroTop abre normal, só perde um detalhe.

| Pacote | Para quê | Ubuntu / Mint | Fedora | Arch | Slackware |
|---|---|---|---|---|---|
| `pciutils` | Nome da placa de vídeo | `sudo apt install pciutils` | `sudo dnf install pciutils` | `sudo pacman -S pciutils` | já vem |
| `dmidecode` | Tipo e velocidade dos pentes de RAM | `sudo apt install dmidecode` | `sudo dnf install dmidecode` | `sudo pacman -S dmidecode` | já vem |
| `polkit` (`pkexec`) | Pedir a senha para mudar prioridade e ler a RAM | já vem | já vem | `sudo pacman -S polkit` | já vem |

Para mostrar os detalhes dos pentes de memória, rode uma vez:

```bash
aerotop --ram
```

Ele pede a senha, lê os dados com o `dmidecode` e guarda em `~/.cache/aerotop/`.

## 📝 Observações

- **GPU:** a aba GPU lê os dados do driver `amdgpu`. Com Nvidia ou Intel o resto funciona, mas essa aba pode ficar vazia.
- **Terminal:** use um terminal com cores de verdade (GNOME Terminal, Konsole, Kitty, Alacritty…). O tamanho ideal é 120×40 ou maior.
- **Leve de verdade:** lê `/proc` e `/sys` direto, sem bibliotecas pesadas, e só redesenha a tela quando algo muda.

## 🛠️ Feito com

[Rust](https://www.rust-lang.org) · [ratatui](https://ratatui.rs) · [crossterm](https://github.com/crossterm-rs/crossterm)

## 📄 Licença

[MIT](LICENSE)
