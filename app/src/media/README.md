# Mapa do subsistema de mídia

Este é o guia de navegação para mudanças em captura, áudio, codificação, decodificação e apresentação. O código está em `app/src/media/`; envio e encaminhamento de pacotes ficam em `app/src/net/`.

## Caminhos principais

| Etapa | Arquivos | O que procurar |
|---|---|---|
| Configuração e captura de tela | `screen.rs` | Fontes, resolução, cadência, sessão de captura, fila de quadros recentes e estatísticas. |
| Captura Wayland | `portal_capture.rs` | Portal do desktop e PipeWire; a taxa é negociada com o compositor. Prefere DMA-BUF, importado e copiado na GPU por `vulkan_linux.rs`, e renegocia para memória comum se falhar. X11 e janelas continuam pelo `xcap`. |
| Captura Windows | `wgc.rs` | Windows Graphics Capture e compartilhamento de texturas D3D11. |
| Conversão e JPEG | `codec.rs` | Formatos de pixel, escala, JPEG, tiles e controle de taxa. |
| H.264 de hardware | `vulkan_h264.rs`, `hw_h264.rs` | Encoder Vulkan Video e Media Foundation; durante movimento, o seletor pode trocar uma vez para MF se Vulkan gerar menos da metade da cadência de captura por duas janelas. |
| H.264 de hardware no Linux | `vulkan_linux.rs`, `nv12.wgsl`, `rgba.wgsl` | Encoder e decoder Vulkan Video, com conversão de cores na GPU; usa a cópia corrigida de `gpu-video` em `app/vendor/`, que permite mudar o bitrate sem novo IDR. |
| Prioridade de threads no Linux | `sched.rs` | Áudio acima e vídeo abaixo das threads comuns. |
| Seleção temporal/fallback | `temporal.rs` | Ciclo de vida do encoder/decoder e troca entre backends. |
| Bitrate | `bitrate.rs` | Pisos, tetos, alocação de orçamento e controlador adaptativo. |
| Decodificação e quadros recebidos | `video.rs` | Armazenamento por stream, fila de decodificação, reordenação enquanto um fragmento é reenviado e pedido de recuperação. |
| Áudio | `audio/`, `voice.rs`, `loopback.rs` | Captura, processamento, ring buffer, reprodução, voz e loopback do Windows. |
| Transporte de mídia | `../net/datagram.rs`, `../net/server/media_router.rs` | Fragmentação/transporte, reenvio de fragmentos de vídeo perdidos e encaminhamento no host. |
| UI de chamada/stream | `../app/streaming.rs`, `../ui/call/` | Ações do usuário, estado de transmissão e apresentação. |

## Invariantes para preservar

- Filas de mídia devem permanecer limitadas; não use uma fila que acumule quadros antigos quando captura ou encoder ficam para trás.
- Resolução e FPS de tela permanecem nos valores escolhidos durante a transmissão. O controlador de bitrate continua separado, preservando os pisos e o comportamento de recuperação após congestionamento.
- Encoders de hardware podem falhar ou não estar disponíveis. Mantenha os fallbacks existentes e propague erros com contexto suficiente para diagnóstico.
- Caminhos acelerados devem evitar cópias e esperas síncronas desnecessárias. Compare o caminho GPU com o fallback CPU antes de mudar a posse ou o formato dos quadros.
- Mudanças no pacote de vídeo podem afetar fragmentação, recuperação, feedback do espectador e fan-out no host. Verifique o remetente e o receptor, não apenas o encoder.
- Testes determinísticos de codec, bitrate, estado temporal e filas são diferentes de ensaios de hardware. Não generalize resultado de benchmark local para capacidade de produção.

## Validação e ensaios

Os testes unitários de mídia ficam nos módulos e suas subpastas. A verificação normal é feita pela CI em `.github/workflows/ci.yml` e pelos comandos de `README.md`.

Existem testes marcados `#[ignore]` que podem abrir a captura de tela, requerer desktop interativo, usar GPU ou medir desempenho. Só os execute mediante pedido explícito e em uma máquina apropriada. As limitações de teste com câmera, microfone, VPN e duração prolongada estão documentadas no README e nas notas da release.

Ao mudar um fluxo, registre no PR/relato qual camada foi alterada, quais backends foram cobertos e quais condições de hardware/rede continuam sem validação.
