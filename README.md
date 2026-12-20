# MultiAudio

Controlador de áudio para Windows, escrito em Rust: toca o mesmo som em **várias saídas ao mesmo tempo** (caixa USB, fone Bluetooth, HDMI, alto-falante do notebook...), com controle de **volume** e **atraso (latência)** em cada uma, para que todas soem sincronizadas.

## Recursos

- Fonte de áudio: captura o que toca em qualquer saída do Windows (loopback WASAPI) ou usa uma entrada (microfone, line-in).
- Várias saídas simultâneas, cada uma com:
  - volume (0–150%) e mudo;
  - atraso de 0 a 1000 ms, ajustável de 1 em 1 ms;
  - balanço esquerda/direita;
  - medidor de nível e o buffer real em ms.
- Controles gerais: volume geral, mudo, balanço, equalizador de 3 bandas (graves/médios/agudos, ±12 dB), mono, limitador e buffer base.
- **Bipe de teste**: toca um bipe por segundo em todas as saídas, para acertar o atraso de ouvido.
- Taxas diferentes por dispositivo (44,1 / 48 / 96 kHz...) são convertidas automaticamente. A diferença de clock entre as placas também é corrigida sozinha, então as saídas não se dessincronizam com o tempo.
- As configurações ficam salvas em `%APPDATA%\MultiAudio\config.json`.

## Como usar

1. **Recomendado:** instale um cabo de áudio virtual, como o [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (gratuito), e defina **CABLE Input** como saída padrão do Windows.
2. Abra o `MultiAudio.exe` e escolha **CABLE Input** como *Fonte do áudio*. Se o cabo estiver instalado, ele é escolhido automaticamente.
3. Marque as saídas que devem tocar e clique em **▶ Iniciar**.
4. Ligue o **Bipe de teste** e aumente o *Atraso* das saídas mais rápidas até o bipe soar junto em todas. Fones Bluetooth costumam ser os mais lentos; as outras saídas geralmente precisam de 100 a 300 ms.

> Por que o cabo virtual? Se a fonte for, por exemplo, o alto-falante do notebook, ele continua tocando o som original sem passar pelo MultiAudio. Então não dá para atrasá-lo, e ele não pode ser usado como saída ao mesmo tempo (o app bloqueia essa combinação).

Se ouvir estalos ou cortes, aumente o **Buffer base**. O contador de "cortes" em cada saída ajuda a identificar o problema.

## Compilar

Requer [Rust](https://rustup.rs).

```powershell
cargo build --release
```

O executável fica em `target\release\multi-audio.exe`. Ele não depende de nenhuma DLL além das do próprio Windows.

Com o toolchain `x86_64-pc-windows-gnu`, é preciso ter o `dlltool` do MinGW no PATH (por exemplo, `winget install BrechtSanders.WinLibs.POSIX.UCRT`). Com o toolchain MSVC padrão, basta ter o Visual Studio Build Tools instalado.

## Como funciona

```
fonte (loopback/entrada) ─► EQ + volume geral ─┬─► buffer ─► reamostragem adaptativa ─► volume/balanço ─► saída 1
                                               ├─► buffer ─► reamostragem adaptativa ─► volume/balanço ─► saída 2
                                               └─► ...
```

Cada saída mantém seu buffer em *buffer base + atraso*. Um controlador ajusta a velocidade de leitura em até ±0,5% para seguir esse alvo. É isso que cria o atraso configurado e também compensa a diferença de clock entre os dispositivos.

Bibliotecas usadas: [cpal](https://github.com/RustAudio/cpal) para o áudio (WASAPI), [egui/eframe](https://github.com/emilk/egui) para a interface e [ringbuf](https://github.com/agerasev/ringbuf) para os buffers.

## Licença

MIT
