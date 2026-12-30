# Lanvox 0.6.0

- Fragmentos de vídeo perdidos na rede são reenviados por até 200 ms, para a tela recebida não travar a cada perda. O reenvio vale em cada trecho (quem transmite, host e quem assiste) cujas duas pontas estejam na 0.6.0. A dica da tela recebida mostra a perda e quantos fragmentos foram recuperados.
- Os buffers de rede para mídia são maiores, dentro do limite permitido pelo sistema.
- Com a janela minimizada ou totalmente coberta, quando o sistema informa isso, o vídeo recebido não é decodificado e a prévia local não é atualizada. O áudio continua.
- O desktop agora roda no Linux (X11 e Wayland), com instalação a partir do código-fonte: credenciais protegidas pelo chaveiro do sistema, ícone na bandeja, atalhos globais, notificações e links `lanvox://`. O README descreve os requisitos.
- No Linux, tela e câmera são codificadas e decodificadas pela GPU quando o driver oferece H.264 por Vulkan Video. No Wayland, a imagem da tela permanece na GPU, da captura à codificação, quando o sistema permite. Nos outros casos, a CPU assume.
- Correções de segurança no Linux: `zbus` 5.19.2 e 6.10.0 e `zvariant` 5.15.2 (RUSTSEC-2026-0724, RUSTSEC-2026-0740 e RUSTSEC-2026-0741).

Esta atualização mantém o protocolo 7: versões anteriores continuam conectando, sem o reenvio. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.

# Lanvox 0.5.1

- Correção de segurança: `serde_json` 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650 e RUSTSEC-2026-0659).
- No Windows, fechar a janela mantém o Lanvox na área de notificação, com conexões, chamadas e alertas ativos. **Sair do Lanvox** no menu do ícone encerra o aplicativo. A opção fica em Preferências › Inicialização, junto de **Iniciar minimizado** quando o Lanvox abre com o Windows.
- O ícone da área de notificação indica não lidas, voz, fala, microfone desativado e áudio desativado. Durante chamadas, o menu e a miniatura da barra de tarefas oferecem microfone, áudio e **Sair da voz**. A barra de tarefas mostra o contador de não lidas e pisca quando chega um alerta com a janela fora de foco.
- Ausência automática após 10 minutos sem atividade (ajustável de 1 a 120). A presença volta a Online quando você retorna, e uma presença escolhida manualmente não é alterada. O computador não entra em suspensão durante chamadas, e o monitor permanece ligado com vídeo ativo.
- **Trocar fonte…** muda o que é transmitido sem desconectar quem está assistindo. Um aviso aparece quando a janela compartilhada é minimizada, fechada ou bloqueia a captura, e o seletor marca janelas protegidas.
- Prévia da câmera antes de ligar, **Ocultar câmera** por participante e opção de mostrar só câmeras e transmissões na grade.
- O controle automático de ganho vem ligado por padrão e pode ser desligado em Configurações › Voz. O atraso ao soltar a tecla de Pressione para falar é ajustável. Há avisos de fala com o microfone desativado e de microfone sem sinal. O áudio acompanha a troca do dispositivo padrão do Windows.
- A prévia da sala de voz mostra quem está presente. O seletor rápido aceita os prefixos `#`, `!`, `@` e `*`. A conversa ganha os atalhos `Ctrl+F`, `Ctrl+P`, `Ctrl+U` e `F1`, e a caixa de entrada tem botão próprio. O tema escuro foi revisado.

Esta atualização mantém o protocolo 7. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele. Fechar a janela agora mantém o aplicativo aberto na área de notificação. A versão 0.5.0 não foi publicada; seu conteúdo está nesta versão.

# Lanvox 0.4.4

- Correção de segurança nas dependências da conexão cifrada: `snow` 0.10.3 (RUSTSEC-2026-0626) e `curve25519-dalek` 5.1.0 (RUSTSEC-2026-0620).

Esta atualização mantém o protocolo 7. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.

# Lanvox 0.4.3

- Telas compartilhadas abrem automaticamente na chamada. **Parar de assistir** suspende imagem e áudio daquela tela, e **Assistir transmissão** retoma.
- Câmeras e telas podem ser destacadas com um clique; **Voltar à grade** remove o destaque sem interromper a transmissão. A janela separada ganhou os mesmos controles.
- Voz recebida com ganho de 3 dB antes do limitador.
- Pacotes atrasados de uma tela que você parou de assistir são descartados e não reaparecem na imagem nem no áudio.
- No Windows, a prévia local da captura por GPU é lida sem bloquear a codificação; o palco mostra o FPS da prévia.

Esta atualização mantém o protocolo 7. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.

# Lanvox 0.4.2

- O compartilhamento monitora a cadência de captura e a saída H.264. No Windows, se Vulkan Video produzir menos da metade da cadência capturada por duas janelas consecutivas, o encoder troca uma vez para Media Foundation por GPU e solicita um keyframe para recuperar o fluxo.
- A troca de backend preserva a resolução e o FPS escolhidos; as métricas exibem captura, saída, filas, perdas e backend ativo para localizar gargalos.
- A saída por Media Foundation após a troca ainda precisa ser medida em uma sessão real com duas máquinas; não há garantia de 60 fps quando o hardware ou a rede não sustentam o perfil.

Esta atualização mantém o protocolo 7. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.
# Lanvox 0.4.1

- O compartilhamento mantém a resolução e o FPS selecionados durante a transmissão; congestionamento pode causar perda de quadros sem reduzir esses valores automaticamente.
- Ajuste do ritmo de envio de datagramas para comportar o bitrate configurado, preservando filas limitadas e recuperação por keyframe.
- No Windows, a reprodução tenta decodificação H.264 por hardware via Media Foundation e usa OpenH264 como fallback.
- Diagnósticos mostram os backends ativos e métricas de captura, envio, fila e decodificação.

Esta atualização mantém o protocolo 7. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.

# Lanvox 0.4.0

- Uma tela parada mantém a resolução escolhida: a ausência de quadros novos (ou de pacotes de um quadro idêntico) deixou de ser tratada como sobrecarga. Quadros idênticos também não são mais convertidos e codificados, reduzindo CPU — especialmente com encoder de GPU.
- A prévia local e o fallback JPEG convertem RGBA/BGRA durante a escala, evitando uma segunda cópia da imagem.
- No Windows, o quadro capturado pode permanecer na GPU: a conversão para NV12 usa texturas Direct3D11. A codificação H.264 prefere Vulkan Video (`gpu-video`), que sustenta 1080p60 em drivers cujo encoder Media Foundation limita a entrada após alguns segundos; Media Foundation e o OpenH264 da Cisco continuam como fallbacks. `LANVOX_CPU_CAPTURE` força o caminho antigo com leitura pela CPU.
- O limite de bitrate de uma tela 1080p60 subiu para cerca de 72 Mb/s e o orçamento padrão do host para 800 Mb/s, para que movimento intenso em 1080p60 não faça o remetente descartar quadros. O alvo começa no limite em vez de subir lentamente a partir de 6 Mb/s.

Esta atualização mantém o protocolo 7. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.

# Lanvox 0.3.4

- Adaptação de vídeo também reduz a resolução quando quem assiste reporta fila ou decodificação congestionada, mantendo o FPS solicitado.
- Prévia local mais nítida e adaptação do compartilhamento para sustentar 60 FPS.

# Lanvox 0.3.3

## Compartilhamento de tela

- Adaptação automática passa a reduzir a resolução quando a captura ou a codificação ficam abaixo da taxa solicitada, preservando 60 FPS até 480p.
- Prévia local passa de 720×405 para 1024×576 com cadência de 30 FPS, mantendo baixo o custo de escala.

Esta atualização mantém o protocolo 7. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.

# Lanvox 0.3.2

## Compartilhamento de tela

- Ajustes na captura, conversão de pixels e codificação H.264 para reduzir o custo do compartilhamento de tela.
- Cadência de captura e pré-visualização alinhadas à taxa solicitada, incluindo 60 FPS.
- Adaptação de resolução mais gradual quando a máquina não consegue acompanhar a codificação.
- Melhorias na leitura de quadros do Windows Graphics Capture e nas métricas de captura e codificação.

Esta atualização mantém o protocolo 7. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.

# Lanvox 0.3.1

## Inicialização e conexão

- Conexão automática à última comunidade ao abrir o aplicativo, com opção de escolher uma comunidade fixa ou desativar a conexão inicial em Preferências › Minha conta › Inicialização.
- Restauração do último canal acessível, sem ativar voz, microfone ou câmera automaticamente.
- Novas tentativas com intervalo progressivo em falhas temporárias de rede, inclusive quando DNS ou VPN ainda não estão disponíveis ao entrar no Windows. A opção Reconectar automaticamente controla as tentativas; Cancelar as interrompe.
- Falhas de autenticação ou dados inválidos interrompem a reconexão automática.

## Integração com o Windows

- Opção Iniciar com o Windows nas preferências e no instalador, ativada por padrão em novas instalações e sem exigir administrador.
- Atualizações automáticas preservam o registro de inicialização; a desinstalação o remove.
- Proteção contra instâncias duplicadas: abrir o Lanvox novamente traz a instância existente para frente, e convites são encaminhados a ela.

Esta atualização mantém o protocolo 7, compatível com a versão 0.3.0. O instalador preserva os dados e a identidade. A instalação encerra o aplicativo e qualquer host executado por ele.
