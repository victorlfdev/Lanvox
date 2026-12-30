# Lanvox

> Antes chamado Huddle. Convites `huddle://`, variáveis `HUDDLE_*` e as pastas de dados antigas continuam aceitos: na primeira execução, as pastas `Huddle` e `HuddleHost` são renomeadas para `Lanvox` e `LanvoxHost`.

Conversas, voz, câmera e compartilhamento de tela em um host próprio, acessível pela LAN ou VPN. Cliente desktop em Rust/egui e host independente.

## Aplicativo

```powershell
cd app
cargo run --locked
```

Escolha seu nome e entre pelo endereço do host ou convite `lanvox://`. O convite contém endereço, token de entrada e impressão digital. Confirme a identidade com o administrador por um canal confiável. Depois da primeira conexão, a chave do host fica fixada; mudanças não são aceitas silenciosamente.

Para hospedar pelo desktop, selecione a interface que aceitará conexões e inicie o host privado. Nas preferências da conta, copie o convite para os amigos. Sair da conversa preserva o host local, mas encerrar o aplicativo encerra a hospedagem. Para disponibilidade permanente, use o host independente.

## Mapa do projeto

O [mapa da arquitetura](ARCHITECTURE.md) descreve os módulos e fluxos principais; [AGENTS.md](AGENTS.md) reúne o contexto mínimo e as orientações de contribuição para agentes.

## Recursos

- DMs e grupos privados com histórico, respostas, edição, exclusão, reações, menções, mensagens fixadas e busca.
- SQLite transacional, histórico paginado, confirmação após gravação, reenvio idempotente, rascunhos e leitura por conversa. Mensagens antigas não são apagadas ao chegar a 5.000. Anexos sem referência após exclusão são removidos; uploads concluídos e não publicados expiram após 24 horas.
- Anexos autorizados, limites, imagens e download por seletor de arquivos. Arquivos não são executados automaticamente.
- Comunidades com proprietário, administradores, membros, convites, remoção/banimento, categorias, ordenação e restrição de canais.
- Perfil, avatar e presença; notificações e ícone na bandeja no Windows e no Linux.
- Chamadas e salas de voz, mute/deafen, volume individual, PTT, dispositivos e teste de microfone. A reprodução de voz recebida tem ganho de 3 dB antes do limitador.
- Antes de entrar na voz, a prévia da sala mostra até quatro participantes pelo nome e quantas outras pessoas estão presentes.
- Para escolher quais telas assistir, desmarque **Assistir automaticamente a novas transmissões na chamada** em Preferências › Compartilhamento de tela. Isso vale para novas inscrições. As telas já abertas podem ser fechadas no cartão da transmissão.
- As telas compartilhadas abrem automaticamente na chamada. O cartão da tela oferece **Parar de assistir** para suspender a imagem e o áudio, e **Assistir transmissão** para retomar. Clique numa câmera ou tela para destacá-la e use **Voltar à grade** para remover o destaque.
- Opus, jitter adaptável, recuperação de perdas, cancelamento de eco AEC3 e supressão de ruído via Sonora.
- O controle automático de ganho (AGC2 do WebRTC, ligado por padrão em Configurações › Voz) roda depois do eco e do RNNoise. Ele eleva aos poucos uma voz baixa, até 30 dB, sem levar o ruído acima de -50 dBFS, e limita picos. No modo Pressione para falar, o atraso ao soltar a tecla é ajustável de 0 a 2000 ms (padrão de 20 ms).
- Durante uma chamada, um aviso aparece quando você fala por cerca de 300 ms com o microfone desativado, no máximo uma vez a cada 30 s. O painel de voz e Configurações › Voz avisam quando o microfone entrega apenas silêncio digital. Isso acontece se o microfone estiver silenciado no Windows ou com defeito, por 8 s desde a abertura ou por 60 s depois de ter funcionado.
- Com o dispositivo padrão selecionado, o Lanvox reabre o áudio quando o Windows muda o microfone ou a saída padrão. Se o dispositivo escolhido for desconectado, o áudio usa o padrão e volta para o escolhido quando ele reaparece. A verificação ocorre a cada 2 s.
- Compartilhamento de tela com resolução e FPS fixos no perfil escolhido, H.264 para movimento (GPU por Vulkan Video, com troca automática para Media Foundation se a saída ficar abaixo de metade da captura em duas janelas consecutivas, e CPU como fallback), regiões JPEG para texto, bitrate adaptável e diagnóstico de captura, encoder, decoder, filas e perdas. O palco mostra o FPS da prévia local junto aos FPS de captura, codificação e envio. No palco remoto, o diagnóstico da tela mostra o tempo entre a inscrição (automática ou manual) e a primeira textura nova preparada para exibição. A troca de encoder preserva resolução e FPS e solicita um keyframe para recuperar o fluxo. No Windows, a recepção tenta decodificação H.264 por hardware via Media Foundation e recua para OpenH264 em CPU. O H.264 usa o binário OpenH264 oficial da Cisco, baixado da Cisco na primeira execução e verificado por SHA-256; pode ser desativado em Configurações › Vídeo, e sem ele o vídeo usa JPEG.
- Áudio estéreo do aplicativo compartilhado no Windows com suporte a process loopback. Capturar uma tela exclui o próprio Lanvox para não retransmitir a chamada. É uma opção explícita no seletor.
- Durante a transmissão, o botão de tela abre **Trocar fonte…** e **Parar transmissão**. A troca mantém quem está assistindo conectado e recomeça a imagem com um quadro-chave. O painel de voz e o cartão da sua tela avisam quando a janela compartilhada está minimizada (os participantes veem a última imagem), quando foi fechada ou quando o aplicativo bloqueia a captura. O seletor também marca as janelas com **Captura bloqueada**.
- Ao ligar a câmera, uma prévia visível só para você permite escolher o dispositivo e o espelhamento. A prévia pode ser desativada nela mesma ou em Configurações › Vídeo. O menu de volume de cada participante oferece **Ocultar câmera** neste dispositivo até sair do Lanvox. Em Configurações › Vídeo, desmarcar **Mostrar participantes sem vídeo** deixa na grade só câmeras e transmissões enquanto houver alguma.
- Conexão assíncrona, reconexão com backoff e dados locais separados por identidade e host.

### Experiência desktop

Em **Preferências › Inicialização**, escolha conectar à última comunidade (padrão), fixar uma comunidade de uma sessão aberta ou desativar a conexão na abertura. O último canal acessível é restaurado; voz, microfone e câmera não são ativados automaticamente. Falhas temporárias de rede permitem novas tentativas com intervalo progressivo quando **Reconectar automaticamente** está ligado; **Cancelar** interrompe essas tentativas.

Em **Preferências › Notificações**, controle os alertas do sistema, a pausa local e a exibição de conteúdo. A pausa não muda sua presença nos servidores. A mesma seção liga o contador de não lidas na barra de tarefas e a ausência automática: depois de 10 minutos sem atividade no teclado e no mouse (ajustável de 1 a 120), a presença passa de Online para Ausente e volta quando você retorna. Uma presença escolhida manualmente não é alterada. A ausência automática vale para o host ativo. As preferências usam navegação lateral em janelas largas e um seletor de seção em janelas estreitas.

No Windows, **Iniciar com o Windows** registra o aplicativo no login do usuário atual, sem exigir administrador. A opção também está disponível no instalador, ativada por padrão em novas instalações. Atualizações automáticas preservam o registro e a desinstalação o remove. A configuração do Windows pode desabilitar a execução no login independentemente do registro do aplicativo.

Por padrão, fechar a janela no Windows mantém o Lanvox na área de notificação. Conexões, chamadas e alertas continuam ativos, e **Sair do Lanvox** no menu do ícone encerra o aplicativo. O ícone muda conforme o estado: em voz, falando, microfone desativado, áudio desativado ou com mensagens não lidas. Durante uma chamada, o menu mostra o microfone e o áudio marcados quando estão desativados, além de **Sair da voz**. A miniatura da barra de tarefas oferece os mesmos três botões. Em **Preferências › Inicialização**, desative a permanência na área de notificação ou escolha iniciar minimizado quando o Lanvox abre com o Windows. Um alerta de mensagem com a janela fora de foco também pisca o botão da barra de tarefas. Durante chamadas, o computador não entra em suspensão. Com tela compartilhada, câmera ligada ou transmissão assistida, o monitor também permanece ligado.

- Busca indexada com filtros, ordenação, paginação e contexto; painéis de fixados e caixa de entrada.
- Na conversa, use `Ctrl+F` para buscar mensagens, `Ctrl+P` para abrir as fixadas e `Ctrl+U` para alternar a lista de participantes. `F1` mostra os atalhos disponíveis.
- Histórico contínuo, datas, não lidas, posição de leitura e seletor rápido `Ctrl+K`. Use `#` para canais de texto, `!` para voz, `@` para conversas diretas e `*` para comunidades. O prefixo sozinho lista destinos daquele tipo.
- Prévia de anexos, arrastar arquivos, colar imagens, galeria com zoom e áudio/vídeo no Windows.
- Emojis pesquisáveis e personalizados, encaminhamento e enquetes.
- Cargos personalizados, permissões por canal/categoria, timeout, modo lento, auditoria, convites e eventos com confirmação de interesse.
- Threads, fóruns com tags, biografia/apelido e imagens de comunidades/grupos.
- Temas escuros, densidade, escala, painéis redimensionáveis e qualidade de câmera configurável.
- No tema escuro padrão, a navegação usa superfícies grafite e as ações principais usam índigo. Em Amigos, a busca ocupa a largura da lista e **Mais opções** reúne ações de grupo, comunidade e host.
- Sessões simultâneas de hosts com rascunhos e mídia isolados. Trocar de host encerra a participação de voz no anterior.
- Notificações por destino, silenciamento temporário e bloqueio local. O instalador Windows registra convites e links de mensagem `lanvox://`.
- Reconexão dos hosts em segundo plano e caixa de entrada paginada diretamente do histórico autorizado.
- Mensagens de voz gravadas no microfone configurado, com prévia e descarte antes do envio. Anexos preparados são recuperados localmente; envios grandes podem retomar os blocos confirmados.
- Permissões básicas editáveis para a comunidade, prévia por membro e pedidos de fala em canais de palco.

O bloqueio local oculta conteúdo e silencia a pessoa neste dispositivo; as permissões de acesso continuam sendo aplicadas pelo host. Arquivos preparados ficam armazenados neste dispositivo até serem removidos ou enviados. A retomada após reiniciar o cliente acontece quando o anexo recuperado é enviado novamente; envios parciais antigos expiram após sete dias e são limpos na inicialização do host ou durante a manutenção.

Interface em português. O desktop Windows tem instalador; no Linux, o desktop é instalado por usuário (abaixo) e o host sem interface também roda em Docker. Navegador, celular e federação entre hosts não são fornecidos por esta versão. Nas demais plataformas, notificações dependem das capacidades do sistema.

O desktop também roda no Linux (X11 ou Wayland via PipeWire), sem pacote de distribuição: em `app/`, `cargo build --release && ./scripts/install-linux.sh` instala para o usuário atual (binário em `~/.local/bin`, ícone, entrada no menu e links `lanvox://`); `--uninstall` remove a instalação e mantém os dados. São necessárias as bibliotecas de desenvolvimento de ALSA, PipeWire, D-Bus, xcb/Xrandr, xkbcommon, Wayland, EGL/GBM e V4L2, além de `clang`; em execução, `curl` (download do OpenH264), `notify-send` e `xdg-open`.

No Linux:
- Credenciais são cifradas com uma chave guardada no chaveiro do sistema (Secret Service: KWallet, GNOME Keyring, KeePassXC). Sem chaveiro, ficam em arquivos acessíveis somente ao usuário e são cifradas quando ele estiver disponível. Uma credencial cifrada só abre com o mesmo chaveiro; para outra máquina, use a exportação portátil.
- Arquivos e pastas criados pelo Lanvox são privados ao usuário, e apenas uma instância do desktop roda por usuário; abrir de novo ou clicar em um link `lanvox://` entrega o pedido à janela aberta.
- Tela e câmera são codificadas e decodificadas em H.264 pela GPU quando o driver oferece essas funções por Vulkan Video. Algumas distribuições compilam o Mesa sem H.264; nelas, e com `LANVOX_H264_SOFTWARE=1`, o trabalho passa para a CPU. A dica da transmissão mostra o que está em uso.
- No Wayland, a imagem da tela permanece na memória da GPU, da captura à codificação, quando o compositor e o driver permitem. Se isso falhar, a captura continua pela memória comum; `LANVOX_CPU_CAPTURE=1` força esse caminho.
- Pela CPU, o H.264 usa o binário OpenH264 da Cisco, baixado por HTTPS e verificado por SHA-256, como no Windows.
- No Wayland, compartilhar uma tela abre o seletor do sistema, e vale a fonte escolhida nele. Recusar o pedido encerra a transmissão.
- Os atalhos globais de microfone e áudio passam pelo portal do desktop, que pede confirmação e permite trocar as teclas nas configurações do sistema; "aperte para falar" fora da janela usa a tecla atribuída lá. Com a janela em foco, as teclas do Lanvox funcionam como no Windows.
- O ícone na bandeja (StatusNotifierItem) mostra o estado da voz e tem as ações rápidas. Fechar a janela encerra o app, porque nem todo desktop exibe a bandeja.
- **Iniciar com a sessão** cria uma entrada em `~/.config/autostart`.
- Não há áudio de aplicativo compartilhado, reprodução de vídeo, prévia de miniaturas nem atualização automática.

## Host independente

No desktop, copie **a chave pública da sua identidade** nas preferências. Ela tem 64 caracteres hexadecimais e difere da impressão digital `SHA256:...` do host. Substitua `CHAVE_PUBLICA_HEX` no comando:

```powershell
cd app
cargo run --locked --no-default-features -- --init-host --data ./data --owner-key CHAVE_PUBLICA_HEX
```

São criados `host-config.json` e `registration-token.secret`, sem imprimir o segredo. Ajuste o bind para o IP da LAN/VPN:

```powershell
cargo run --locked --release --no-default-features -- --server --data ./data --bind 192.168.1.20
cargo run --locked --no-default-features -- --check 192.168.1.20:47800
cargo run --locked --no-default-features -- --help
```

O padrão é `127.0.0.1`, recusando novas identidades sem convite, allowlist ou chave de proprietário. O processo precisa escrever na pasta de dados. TCP e UDP usam a porta 47800. TCP transporta comandos/dados por Noise; UDP transporta mídia autenticada/cifrada com chaves de sessão e proteção contra replay. Se UDP estiver indisponível, existe fallback pelo TCP cifrado, com menor isolamento entre voz e vídeo. O cliente mostra o caminho e as métricas. Fragmentos de vídeo perdidos são reenviados por até 200 ms, em cada trecho (quem transmite, host, quem assiste) cujas duas pontas tenham essa função; versões anteriores continuam conectando, sem o reenvio. A dica da tela recebida mostra a perda e quantos fragmentos foram recuperados.

Para obter o convite a compartilhar (o segredo de entrada fica protegido pelo Windows e nunca é impresso por outros comandos), rode no mesmo usuário que criou a pasta, depois de iniciar o host ao menos uma vez:

```powershell
cargo run --locked --no-default-features -- --print-invite --data ./data --address 192.168.1.20 [--copy]
```

> Não execute `--print-invite` onde a saída seja registrada ou publicada (workflow de CI, log público, transmissão de tela). Prefira `--copy`.

Isso imprime (ou, com `--copy`, copia no Windows) `lanvox://ENDERECO:PORTA?token=...&fingerprint=...`. O convite contém o segredo de entrada, portanto equivale a uma senha de acesso: envie por canal confiável. `--address` é obrigatório se o bind for `0.0.0.0`. Nada além do segredo de entrada e da impressão digital pública do host é exposto.

`--check` verifica apenas alcance TCP. Em VPN roteada, use endereço/DNS ou convite: broadcast local não é garantido. Configure as duas portas no firewall e na VPN. Não é necessário publicar diretamente na internet.

Variáveis: `LANVOX_NAME`, `LANVOX_BIND`, `LANVOX_PORT`, `LANVOX_DATA`, `LANVOX_CONFIG`, `LANVOX_OWNER_KEY`, `LANVOX_REGISTRATION_TOKEN_FILE`, `LANVOX_MAX_CONNECTIONS`, `LANVOX_VIDEO_BUDGET_MBPS`, `LANVOX_PUBLIC_ADDRESS` (endereço do convite, como `--address`), `LANVOX_NO_DISCOVERY` (com qualquer valor, o desktop não procura hosts na rede local), `LANVOX_CPU_CAPTURE` (força a leitura de tela pela CPU), `LANVOX_H264_SOFTWARE` (força H.264 por CPU). Segredos de entrada são lidos de arquivo. Veja [Docker](app/DOCKER.md).

### Bitrate de vídeo adaptável

Compartilhamento em **480p e 720p usa alvo de 3 Mb/s**, em qualquer FPS disponível. Em resoluções maiores, a tela começa no limite da resolução (cerca de **72 Mb/s em 1080p60**); câmera começa em **1 Mb/s**. Source/Original segue o tamanho efetivo da origem. Esses são tetos, sem preenchimento artificial de banda: conteúdo estático pode consumir menos. O alvo de bitrate diminui com perdas/filas e volta a subir 5% após cinco segundos saudáveis, limitado pela resolução escolhida e pelo orçamento do host. A resolução e o FPS escolhidos permanecem fixos durante a transmissão; sob sobrecarga, o app pode perder quadros, mas não os reduz automaticamente. Com a janela do Lanvox minimizada ou totalmente coberta, quando o sistema informa isso, o vídeo recebido não é decodificado e a prévia local não é atualizada; o áudio continua. Os ajustes H.264 ocorrem no encoder em execução; se o driver rejeitar a mudança, há fallback para CPU com novo quadro-chave.

O host divide por padrão **800 Mb/s de vídeo**, contabilizando cada cópia enviada aos espectadores. O `docker-compose.yml` do projeto define **72 Mb/s**, o que reduz a qualidade com várias telas ou espectadores; ajuste o valor à sua conexão. Configure outro orçamento com `LANVOX_VIDEO_BUDGET_MBPS` (inteiro em Mb/s, de 1 a 100000). Reserve banda adicional para áudio, cabeçalhos, rajadas e outros serviços: o orçamento distribui alvos médios, não mede automaticamente a capacidade da internet nem é um limitador rígido de pacotes.

Cinco participantes com cinco câmeras e duas telas em 1080p60, todos assistindo aos outros quatro, exigem pelo menos **68 Mb/s de vídeo na saída do host**, com 6 Mb/s por tela e 1 Mb/s por câmera. Para todos os vídeos chegarem ao limite de qualidade, com câmeras em 720p, são cerca de **636 Mb/s**. Com as duas telas em 480p/720p, o mínimo cai para **44 Mb/s**. Se a soma dos pisos ultrapassar o orçamento, eles são preservados e aparece um aviso nos diagnósticos de vídeo; a fluidez deixa de ser garantida.

Feedback autenticado dos espectadores considera falhas de decodificação/recuperação e atraso na fila do decoder. O host também considera filas e descartes no encaminhamento. Aumentos exigem feedback recente de todos os espectadores; reportes antigos ou ausentes não autorizam crescimento. O bitrate continua adaptável, mas a resolução e o FPS não mudam durante o compartilhamento. Isso não substitui os testes com dispositivos, jogos e rede reais.

## Identidade e privacidade

> **O administrador do host pode ler tudo o que está armazenado nele**: mensagens, anexos e conversas privadas (DMs e grupos). Não há criptografia de ponta a ponta que o exclua. O Noise protege apenas o caminho entre cliente e host. Só entre em um host cuja pessoa administradora você conheça e em quem confie. O app avisa isso na tela de entrada, nas conversas privadas e nas configurações.

> **Convites e backups são segredos.** Um convite `lanvox://…?token=…` equivale a uma senha de acesso; um backup contém chaves do host e conversas. Nunca os coloque no Git, em Releases, em issues, em logs de CI ou em capturas de tela públicas. O `.gitignore` já ignora `*.lanvox-backup`, bancos `*.sqlite3`, `host-config.json`, `*.secret`, `*.key` e `invite*.txt`.

A identidade do usuário usa Ed25519. Sua chave privada fica na configuração do usuário em `Lanvox/identity.key`; exporte pelas preferências e guarde uma cópia privada. Importar exige desconexão e mantém backup da identidade anterior.

O host mantém chave própria de transporte e token junto aos dados. Conhecer um nome ou ID não concede acesso a uma conversa. Noise protege o canal cliente–host; o administrador controla os dados armazenados. Não há criptografia das mensagens de ponta a ponta que exclua o administrador.

Protocolo 7 requer atualizar host e clientes juntos. O JSON anterior é importado para SQLite e preservado como `pre-sqlite.json`. A migração local de identidades anteriores mantém a proteção contra apropriação de nome; não apague chaves para tentar recuperar uma conta.

## Backup e restauração

Guarde backups fora da pasta do projeto, em local privado. Nunca os publique nem os anexe a Releases ou issues.

```powershell
cargo run --locked --no-default-features -- --backup ./amigos.lanvox-backup --data ./data
cargo run --locked --no-default-features -- --restore ./amigos.lanvox-backup --data ./data-restaurados
```

O bundle inclui banco consistente, chaves do host e arquivos padrão de configuração/entrada na pasta de dados. Contém segredos: guarde-o como uma credencial. Configurações apontando para arquivos externos exigem preservar esses arquivos também.

A restauração valida o banco, recusa caminhos inesperados e não sobrescreve dados. Use uma pasta nova e aponte `--data` para ela. Extensão `.sqlite3` no destino seleciona backup somente do banco. O backup administrativo dentro da comunidade também copia apenas o banco.

## Distribuição Windows

O desktop precisa de C/C++ e CMake para codecs nativos. O script detecta CMake do Visual Studio ou aceita `CMAKE` apontando para o executável.

```powershell
cd app
./scripts/package-windows.ps1 -RequireInstaller
```

O instalador usa Inno Setup (`LANVOX_ISCC` pode indicar `ISCC.exe`), instala por usuário e preserva os dados na desinstalação. Sem Inno Setup, omita `-RequireInstaller` para gerar somente o ZIP. Artefatos, licenças e hashes ficam em `app/target/distribution/`.

Binários locais não recebem assinatura Authenticode automaticamente; distribuição assinada exige o certificado do responsável.

O app atualiza a si mesmo a partir das Releases do GitHub, com manifesto assinado (Configurações › Minha conta › Atualizações). Como publicar versões: [RELEASING.md](RELEASING.md).

## Validação

```powershell
cd app
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo clippy --locked --no-default-features --all-targets -- -D warnings
cargo test --locked --no-default-features
```

Câmera e captura reais ficam ignoradas na suíte determinística. Executar os testes ignorados acessa dispositivos:

```powershell
cargo test --locked -- --ignored --nocapture --test-threads=1
```

QA visual sem dispositivos nem preferências pessoais:

```powershell
cargo run --locked -- --screenshot ./target/qa/chat.png --screenshot-view chat
cargo run --locked -- --screenshot ./target/qa/settings.png --screenshot-view settings --screenshot-size 940x500
```

Também existem modos `home`, `friends`, `dm`, `call`, `voice-settings`, `video-settings`, `stream-settings`, `manage`, `profile`, `group`, `share`, `appearance`, `search`, `inbox`, `roles`, `events`, `expressions`, `forum` e `poll`. Dados e métricas da demonstração não são medições.

Para conferir janela mínima, escala ampliada e títulos longos, combine `--screenshot-size 940x500 --screenshot-scale 1.4 --screenshot-long-names`. O modo `participants` também permite conferir o diálogo de participantes em janelas estreitas. A demonstração usa dispositivos fictícios e não grava preferências pessoais.

Ao selecionar um canal de voz, o cliente mostra a sala antes de entrar; use **Entrar na voz** para participar. Trocar de conversa encerra uma gravação de mensagem de voz em andamento e preserva o áudio como rascunho local, recuperado ao voltar à conversa. O envio continua exigindo anexar e enviar; **Descartar** remove o rascunho.

Qualidade em VPN real, dispositivos e uso prolongado precisam de ensaios nas máquinas dos participantes.

## Licença

Distribuído sob a [Licença Apache 2.0](LICENSE). Consulte também o arquivo [NOTICE](NOTICE).

O Lanvox é um projeto independente, sem vínculo com o Discord Inc. ou com qualquer outra plataforma de conversa ou voz.
