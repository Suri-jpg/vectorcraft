# VectorCraft para Tablets Android (ARM64)

Versão nativa do **VectorCraft** otimizada para tablets Android (como Samsung Galaxy Tab com S Pen, Lenovo Tab, Xiaomi Pad, etc.), compilada com **wgpu (Vulkan / OpenGL ES)**, suporte nativo a **stylus/S Pen**, **rejeição de palma** e **HUD tátil de modificadores**.

---

## Como Baixar e Instalar no Tablet

### 1. Baixar o APK
1. Acesse a aba **[Releases](../../releases)** deste repositório.
2. Abra a release mais recente (tag `android-v*`).
3. Em **Assets**, baixe o arquivo **`vectorcraft-android-tablet-arm64.apk`**.

> **Requisitos:** Tablet Android **64-bit (`arm64-v8a`)** com **Android 8.0 (API 26) ou superior** (recomendado Android 12+ com Vulkan e suporte a páginas de 16 KB).

### 2. Instalar no Tablet (Direto pelo Navegador/Gerenciador de Arquivos)
1. Abra o arquivo `vectorcraft-android-tablet-arm64.apk` na pasta **Downloads** (pelo app *Meus Arquivos* / *Files*).
2. Se o Android pedir permissão para instalar aplicativos de fontes desconhecidas:
   - Toque em **Configurações** (*Settings*).
   - Ative **"Permitir desta fonte"** (*Allow from this source*) para o navegador ou gerenciador de arquivos usado.
3. Volte e toque em **Instalar** (*Install*).
4. Se o Play Protect exibir um aviso por ser um APK assinado com chave de desenvolvimento/CI, toque em **Mais detalhes** → **Instalar mesmo assim** (*Install anyway*).

### 3. Instalação Alternativa via PC (ADB)
Se preferir instalar pelo computador com Depuração USB ativada:
```bash
adb install -r vectorcraft-android-tablet-arm64.apk
```

---

## Recursos Otimizados para Tablet & S Pen

- **Caneta S Pen / Stylus:** captura de alta frequência (240 Hz coalesced samples) com pressão, inclinação (tilt) e botão lateral mapeado.
- **Rejeição de Palma:** enquanto a caneta estiver próxima ou desenhando na tela, toques acidentais da palma são ignorados automaticamente.
- **Alvos de Toque Ampliados:** densidade `Size::Comfortable`, alças de seleção, âncoras de nós e tolerâncias de snap ampliadas para uso confortável com dedo e caneta.
- **HUD Tátil de Modificadores:** barra flutuante com **`SHIFT`**, **`ALT`**, **`CTRL`**, **`SPACE`**, **`UNDO`**, **`REDO`** e **`ESC`**:
  - **Segurar** o botão aplica o modificador enquanto você desenha com a outra mão.
  - **Toque rápido** trava/destrava (*tap-to-latch*) o modificador.
  - Pode ser alternado pelo comando **View → Show Touch Modifiers**.
- **Seletor de Arquivos Nativo (SAF):** abrir, importar e salvar arquivos usando o Storage Access Framework do Android.
