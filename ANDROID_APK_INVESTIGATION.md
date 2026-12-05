# Investigação do APK VectorCraft

Data da análise: 2026-12-05.

## Conclusão técnica

A causa confirmada no fluxo é a assinatura efêmera. O script gerava uma nova RSA debug keystore em cada execução para o mesmo package `ai.storyteller.vectorcraft`. A comparação das releases `android-v14`, `android-v21` e `android-v22` encontrou três certificados diferentes, embora todas usem o mesmo package. Uma instalação anterior assinada por outra execução é rejeitada pelo Android como conflito de assinatura, normalmente exibido apenas como “App não instalado”.

O alinhamento 16 KiB não é a causa do APK `android-v22`. A primeira conta local estava errada porque usava o extra field do diretório central ZIP. Recalculando com o cabeçalho local, a biblioteca começa no offset `114688`, que é múltiplo de `16384`. O ELF AArch64 extraído tem os quatro segmentos `PT_LOAD` com `Align 0x4000`. A validação oficial `apksigner` também confirmou assinatura v2 e v3 válidas.

A causa não pode ser descartada para um tablet específico sem o modelo, a versão Android e o log do Package Installer. O APK contém somente `arm64-v8a`; um dispositivo apenas `armeabi-v7a` ou x86 recusará o pacote. A versão publicada declara `minSdk 26`, `targetSdk 35`, package `ai.storyteller.vectorcraft` e Activity `ai.storyteller.vectorcraft.VectorCraftActivity`.

## Evidências do APK android-v22

A release está em [android-v22][1], com APK em [download direto][2]. O SHA-256 local é `40e94fc4a75dec5bacab0f52666d82825dc404a463e00f9b3c27c3c8335bcbb6`, e o tamanho é `284738398` bytes. `unzip -t` passou sem erros. O APK contém `AndroidManifest.xml`, `classes.dex`, `lib/arm64-v8a/libvectorcraft_android.so` e assinatura `META-INF`.

A biblioteca nativa está descompactada e começa no offset local `114688`, com resto zero módulo `16384`. Os quatro `PT_LOAD` do ELF usam `Align 0x4000`. A verificação oficial do Android Build Tools 35.0.1 retornou `Verified using v2 scheme: true` e `Verified using v3 scheme: true`, com certificado RSA-2048 de DN `CN=VectorCraft Tablet Debug, O=Storytold, C=US` e fingerprint SHA-256 `a56ecec8d9c8b944029f433310adec9db871515aa3d46bd3b7f643ee32e61636`.

## Comparação entre releases

As releases anteriores também têm alinhamento local correto do `.so`: `114688 % 16384 = 0`. Porém, os certificados são diferentes: `android-v14` usa `187a65e8480194a3666b04b8e38dbda0d8f063e63357e99017a253db2008a24`, `android-v21` usa `2acfbdfdacfd9918c0d2c484fd3902108c79b031cdacb7ca96c67953bdc52a92`, e `android-v22` usa `a56ecec8d9c8b944029f433310adec9db871515aa3d46bd3b7f643ee32e61636`.

## Correção aplicada

`packaging/android/build-apk.sh` agora aceita `ANDROID_SIGNING_KEYSTORE_B64`, `ANDROID_SIGNING_STOREPASS`, `ANDROID_SIGNING_KEYPASS` e `ANDROID_SIGNING_KEY_ALIAS`. O workflow encaminha esses secrets ao build. Quando a keystore persistente estiver configurada no repositório, futuras versões usarão a mesma identidade de assinatura. Sem ela, o script ainda gera um APK de diagnóstico, mas emite aviso explícito de que a chave é efêmera.

O script também verifica `zipalign -c -P 16`, integridade ZIP, `apksigner verify --verbose --print-certs`, package, ABI e alinhamento ELF. A versão do manifest foi incrementada para `versionCode 2` e `versionName 0.25.2-tablet`.

A release pública não deve ser considerada uma atualização segura até que os quatro secrets de assinatura sejam configurados com a keystore autorizada do aplicativo. Não foi colocada chave privada no repositório.

## Referências

[1]: https://github.com/Suri-jpg/vectorcraft/releases/tag/android-v22 "VectorCraft Android v22"
[2]: https://github.com/Suri-jpg/vectorcraft/releases/download/android-v22/vectorcraft-android-tablet-arm64.apk "APK VectorCraft Android v22"
[3]: https://github.com/Suri-jpg/vectorcraft/actions/runs/47207819496 "Action VectorCraft Android build #22"
[4]: https://developer.android.com/guide/practices/page-sizes "Android support for 16 KB page sizes"
[5]: https://developer.android.com/studio/command-line/apksigner "Android apksigner documentation"
