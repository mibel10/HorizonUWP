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
