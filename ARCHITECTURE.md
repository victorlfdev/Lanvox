# Mapa da arquitetura

O Lanvox é um único pacote/binário Rust em `app/`, não um workspace de crates. `app/src/main.rs` declara os módulos da aplicação. A feature padrão `gui` inclui a experiência desktop; `--no-default-features` compila o host sem interface. Essa fronteira é controlada por features e `cfg`, não por crates independentes.

## Mapa de código

| Área | Local | Responsabilidade |
|---|---|---|
| Inicialização e CLI | `app/src/main.rs`, `startup.rs`, `host_cli.rs` | Inicialização desktop, argumentos e execução do host. |
| Modelo e protocolo | `app/src/model.rs`, `protocol.rs`, `auth/` | Tipos compartilhados, mensagens de controle, identidade e autenticação. |
| Estado e sessões do cliente | `app/src/app*.rs`, `state.rs`, `settings.rs` | Estado da interface, conexões, preferências e operações do cliente. |
| Interface | `app/src/ui/` | Renderização egui, dividida em chat, chamadas, comunidade, modais e navegação. |
| Host e rede | `app/src/net/` | Servidor, conexão, descoberta, datagramas, filas e encaminhamento de mídia. |
| Persistência | `app/src/storage.rs`, `app/src/storage/` | SQLite, migrações, histórico, anexos, busca e retenção. |
| Mídia | `app/src/media/` | Captura, codecs, áudio, vídeo, adaptação e reprodução. Consulte o [mapa de mídia](app/src/media/README.md). |
| Integração Linux | `app/src/linux_desktop.rs`, `app/src/keyring.rs` | Bandeja, atalhos pelo portal, repasse para a instância aberta e chave das credenciais no chaveiro. |
| Empacotamento e entrega | `app/scripts/`, `app/packaging/`, `.github/workflows/` | Instalador Windows, instalação Linux por usuário, scripts de release e CI. |

`app/vendor/` contém cópias modificadas de duas dependências, `gpu-video` (codificação e decodificação por Vulkan Video) e `nokhwa-bindings-windows` (câmera no Windows). Trate-as como código de terceiros e edite-as apenas quando a tarefa exigir uma correção específica na própria dependência.

## Fluxos úteis para navegação

### Mensagem e persistência

Comece pela ação em `app/src/ui/chat/` ou `app/src/app_workspace/`; siga o estado em `app/src/state.rs` e `app/src/model.rs`, o protocolo em `app/src/protocol.rs`, o tratamento em `app/src/net/` e a gravação em `app/src/storage/`. Uma mudança de comando ou evento costuma exigir conferir os dois lados da conexão e os testes correspondentes.

### Compartilhamento de tela

Comece em `app/src/app/streaming.rs` para o acionamento, `app/src/media/screen.rs` para a sessão de captura/encoder e `app/src/net/datagram.rs` / `app/src/net/server/media_router.rs` para transporte. A apresentação e decodificação passam por `app/src/media/video.rs` e `app/src/ui/call/`. Os detalhes dos backends de captura e H.264 estão no mapa de mídia.

## Limites de mudança

- `model.rs` e `protocol.rs` são interfaces entre cliente e host: altere-os quando o comportamento realmente exigir um contrato novo e confira compatibilidade, autorização e testes dos dois lados.
- `storage.rs` e `storage/` são o limite de persistência. Mudanças de schema precisam incluir migração e preservar dados existentes.
- Evite extrair crates ou reestruturar vários domínios como parte de uma correção funcional. Uma extração deve ter fronteira estável, dependências direcionais e benefício medido; até lá, mantenha os módulos existentes coesos.
- Os testes vivem junto aos módulos ou em `tests/` próximos deles. A CI está definida em `.github/workflows/ci.yml`; comandos de validação estão em `README.md`.

## Contexto e documentos

`README.md` e `RELEASE_NOTES.md` descrevem o produto atual e releases. [`docs/historico/CORRECOES.md`](docs/historico/CORRECOES.md) registra uma etapa de correção passada. [`docs/historico/IMPLEMENTACAO.md`](docs/historico/IMPLEMENTACAO.md) é um registro histórico da versão 0.1.0. As análises detalhadas sob `analise/` e `ANALISE_TECNICA.md` são locais e ignoradas pelo Git; não são necessárias para implementar mudanças atuais.
