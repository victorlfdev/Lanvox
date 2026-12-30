# Contrato entre cliente e host

Os comandos, eventos e campos estão em `app/src/model.rs` (`WorkspaceCommand`, `WorkspaceEvent`, `CommunityCommand`, `CommunityEvent`, `QueryCommand`), e o envelope e os limites de pacote, em `app/src/protocol.rs`. Este documento não repete essas listas: registra as regras que os tipos não mostram e que os dois lados precisam respeitar.

`model.rs`, `protocol.rs` e `net/server.rs` são interfaces compartilhadas entre cliente e host. Edite-os quando a mudança de comportamento exigir um contrato novo e confira os dois lados, a autorização, a compatibilidade e os testes.

## Formato e compatibilidade

- As mensagens usam `bincode`, que identifica as variantes pela posição no enum. Acrescente variantes novas no fim; inserir, remover ou reordenar muda o significado das existentes.
- `bincode` não aceita campo ausente nem bytes sobrando. Acrescentar ou alterar um campo de uma mensagem existente quebra o formato, mesmo com `#[serde(default)]`, e exige aumentar `PROTOCOL_VERSION`.
- `ATTACHMENT_CHUNK_BYTES` também é a unidade de armazenamento dos anexos: não pode mudar depois que existirem dados.

## Envio, confirmação e erros

- `Send`, `CreatePoll`, `Forward` e os envios de arquivo levam um `operation` escolhido pelo cliente, de 1 a 128 bytes e único por usuário. Repetir a operação concluída devolve a mesma confirmação, sem duplicar. Ao tentar de novo, o cliente deve reutilizar o mesmo `operation`.
- `Ack` e `Uploaded` só são enviados depois da gravação.
- Uma falha volta como `WorkspaceEvent::Error { operation, reason }`. `operation` só vem preenchido nos comandos que o têm, exceto `UploadAbort`. Falhas de download voltam como `DownloadFailed`.
- `Query { id, command }` associa a resposta à consulta: o host responde com `QueryReply` e o mesmo `id`, inclusive em caso de erro. Consultas não podem ser aninhadas.
- Cada usuário pode enviar 150 comandos a cada 10 segundos. Mídia, cursor, ping, `UploadChunk` e `DownloadChunk` não entram nessa conta.

## Autorização

- O host verifica toda permissão; o que a interface esconde não é proteção. Snapshots, eventos e buscas só incluem canais que a pessoa pode acessar.
- Em DMs e grupos (`guild = 0`), só os membros têm acesso, e o administrador da comunidade não tem privilégio especial. `OpenConversation` exige que os participantes sejam amigos e reutiliza a DM existente.
- Nas comunidades, o proprietário do host, o proprietário e os administradores têm todas as permissões. Para os demais, o cargo básico (posição 0) soma-se aos cargos atribuídos e depois valem as regras da categoria e, por último, as do canal. Em cada nível, a ordem é todos, cargos e membro; no mesmo passo, permitir vence negar.
- Uma lista `allowed` não vazia restringe o canal a quem está nela. Um banimento retira todo o acesso.
- Discussões herdam o acesso do canal de origem e não podem ser aninhadas.
- Ninguém concede permissões que não possui nem altera cargos iguais ou superiores ao seu. Só o proprietário altera o cargo básico, que se limita às permissões de membro.
- Escrever também depende de não estar em timeout, de a discussão não estar arquivada, do modo lento e do estilo do canal: fóruns só aceitam publicações, e anúncios exigem permissão de moderar mensagens.
- Mudanças de cargos e permissões retiram da voz e da transmissão quem perdeu o acesso.

## Limites

| Item | Limite |
|---|---|
| Texto da mensagem | 2.000 caracteres |
| Anexos por mensagem | 8, enviados pelo próprio autor na mesma conversa |
| `Upload` e `Download` em uma única mensagem | 8 MiB |
| Arquivo enviado em blocos | 100 MiB |
| Envios simultâneos em blocos por usuário | 3 |
| Armazenamento de anexos do host | 4 GiB, incluindo envios em andamento |
| Página de histórico e de fixadas | 100 mensagens |
| Convite de comunidade | 1 a 100 usos, 1 a 168 horas |
| Enquete | 2 a 10 opções distintas |

## Arquivos em blocos

- Envio: `UploadBegin` ou `UploadBeginResumable`, depois `UploadChunk` em ordem e `UploadFinish`. Todo bloco tem 128 KiB, exceto o último. O host confirma cada um com `UploadProgress`, e o cliente mantém no máximo 8 blocos sem confirmação.
- `UploadBeginResumable` vincula o envio ao SHA-256 e aos metadados do arquivo. O host responde com `UploadResumePoint`, de onde o cliente continua, e confere o SHA-256 no fim. A permissão é verificada no início e no fim.
- Um envio retomável parado expira após 7 dias. Os demais são descartados na desconexão ou após 15 minutos parados. Anexos concluídos e não publicados expiram após 24 horas.
- `DownloadChunk` devolve até 512 KiB por vez. Com `DownloadDeferred`, o cliente repete a mesma posição depois do tempo informado.

## Sessão, identidade e mídia

- `WorkspaceCommand::Pinned { channel }` consulta até 100 mensagens fixadas no armazenamento, com autorização; retorna `WorkspaceEvent::Pinned { channel, messages, details }`.
- Leitura confirma com `WorkspaceEvent::Read { channel, message }`, sem retransmitir avatares e detalhes do workspace.
- `WorkspaceCommand::RotateIdentity { old_public_key, new_public_key, nonce, old_signature, new_signature }` exige duas assinaturas Ed25519 do transcript público `identity_rotation_transcript(user, old, new, nonce)`. As chaves e nonce são `[u8;32]`; assinaturas são `Vec<u8>` de 64 bytes. Confirmação `WorkspaceEvent::IdentityRotated { public_key, nonce }` somente após commit durável. O último receipt por usuário permite repetir o mesmo comando sem outra rotação.
- O cliente precisa salvar a chave nova pendente de forma protegida antes de solicitar rotação, manter a anterior até confirmação e recuperar a conexão usando a pendente se a resposta se perder. As identidades locais são específicas por host.
- `WorkspaceCommand::SetHostAccess { user, allowed }` é exclusivo do proprietário do host. Desabilitar revoga a chave persistida e fecha a sessão. `WorkspaceSnapshot.disabled_users` é informado apenas ao proprietário. `ServerOptions.revoked_keys` tem prioridade sobre owner/allowlist/token/identidade conhecida e não pode ser revertido pela UI.
- O protocolo é v7 (`PROTOCOL_VERSION`, em `app/src/auth.rs`) e a descoberta usa o marcador `HUDDLE7` (`DISCOVERY_MAGIC`, em `app/src/protocol.rs`), que mantém o nome antigo do projeto de propósito. Conexão de controle Noise cifrada e mídia em datagramas AEAD. `MediaRouter` encaminha mídia sem adquirir o mutex de persistência e mantém orçamento por usuário entre atualizações de autorização.
- Datagramas com contagem de fragmentos zero são controle (anúncio e pedido de reenvio) e são ignorados por versões sem essa função. O bit 15 da contagem marca um fragmento reenviado, cujo conteúdo começa pela sequência original (8 bytes); só é enviado a quem anunciou suporte. O reenvio usa sequência nova, é limitado por sessão e só responde a endereço verificado.
