# Horizon UWP (Xbox One Dev Mode)

Projeto UWP C++/WinRT (`x64`) que empacota o `horizon-uwp` (`horizon-client` em Rust) para rodar no **Xbox One Dev Mode**.

## Pré-requisitos no PC
- Rust `nightly` com `rust-src` (`rustup toolchain install nightly --component rust-src`)
- Visual Studio (workload **Desenvolvimento da Plataforma Universal do Windows** + C++/WinRT)
- Windows 10/11 SDK (`10.0.19041.0`+)

## Como compilar e empacotar (Etapas 18–20)

1. **Preparar os recursos do Minecraft 26.3 no PC**:
   ```powershell
   cargo run -p horizon-prepare
   .\packaging\xbox-uwp\prepare_assets.ps1 -Mode Bundle
   ```
   *(Ou use `-Mode PrintPortalSteps` para enviar via Xbox Device Portal para `LocalFolder\horizon-26.3`.)*

2. **Compilar a lib Rust + copiar `d3dcompiler_47.dll`**:
   ```powershell
   .\packaging\xbox-uwp\build_uwp.ps1 -Configuration Release
   ```

3. **Testar localmente em AppContainer (Etapa 18)**:
   - Abra `packaging\xbox-uwp\HorizonUWP.sln` no Visual Studio (`Release | x64`).
   - Selecione **Local Machine** e pressione `F5`.

4. **Deploy no Xbox One Dev Mode (Etapas 19–20)**:
   - No Xbox One, entre no **Dev Home** e anote o IP do console.
   - No Visual Studio, troque o destino para **Remote Machine**, informe o IP do Xbox (Universal Authentication) e pressione `F5` — ou gere o `.msix`/`.appx` com `-PackageAppx` e instale pelo Xbox Device Portal (`https://<IP-DO-XBOX>:11443`).

## Xbox One S pelo Device Portal

- Use o MSIX x64 da versão 0.1.1.0 e as dependências x64 da mesma compilação que ainda faltarem no console. Confira a versão instalada no Dev Home.
- O workflow do GitHub gera o pacote sem os arquivos do Minecraft. Para uma instalação só pelo MSIX, prepare os recursos no PC e use `-Mode Bundle` antes de compilar. Para envio separado, confira se existe `LocalState/horizon-26.3/horizon-resources.json` e copie a árvore completa. Um ZIP solto não é extraído pelo jogo.
- Se os dois locais contiverem o manifesto de recursos, o jogo prefere a cópia em LocalState. Se um envio foi interrompido depois de copiar o manifesto, conclua o envio ou renomeie a pasta incompleta para testar os recursos do MSIX.
- Ao testar, abra pelo Dev Home e confira se chega ao menu, se responde ao controle e se fecha e reabre. No File Explorer do Device Portal, procure em LocalAppData → HorizonUWP → LocalState.
- `startup.log` é reiniciado em `Initialize`. Confira a data do arquivo. Se a execução atual não chegar a essa etapa, verifique a ativação, as dependências do pacote e os relatórios de falha do portal. `Rust init begin` indica entrada no cliente. `First tick returned` indica que o primeiro ciclo terminou, sem garantir que o quadro apareceu. `Rust requested exit` indica saída pelo cliente. Consulte `logs/latest.log` e `crash-reports` para identificar o erro.
