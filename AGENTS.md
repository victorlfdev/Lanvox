# Orientações para agentes

O Lanvox é um único pacote Rust em `app/`; rode os comandos `cargo` de lá. [ARCHITECTURE.md](ARCHITECTURE.md) mapeia os módulos e os fluxos; para captura, áudio e vídeo, use [`app/src/media/README.md`](app/src/media/README.md).

## Mudanças que cruzam módulos

- O mesmo código compila como desktop (feature `gui`, padrão) para Windows e Linux e como host sem interface (`--no-default-features`). Uma mudança pode passar em uma dessas combinações e quebrar outra.
- Protocolo, permissões, identidade e persistência envolvem cliente e host: confira os dois lados e atualize o [IMPLEMENTATION_CONTRACT.md](IMPLEMENTATION_CONTRACT.md).
- Preserve os limites de fila, a autenticação, a idempotência e a compatibilidade de banco e protocolo. Só os altere quando a tarefa pedir.
- Mudança incompatível no protocolo exige aumentar `PROTOCOL_VERSION` (`app/src/auth.rs`), o que obriga host e clientes a atualizarem juntos; veja a política de versões em [RELEASING.md](RELEASING.md).
- Mudança de schema exige migração em `app/src/storage/migrations.rs` e aumento de `SCHEMA_VERSION` (`app/src/storage.rs`). As migrações só avançam: um banco mais novo que o app não abre.
- `app/vendor/` contém cópias corrigidas de dependências de terceiros, ligadas por `[patch.crates-io]`. Edite-as só para corrigir a própria dependência.

## Textos e documentação

- Textos da interface e documentação em português; comentários no código e mensagens de commit em inglês.
- Atualize o `README.md` quando o comportamento visível ao usuário mudar, e o `RELEASE_NOTES.md` só ao preparar uma release.
- `CORRECOES.md` e `IMPLEMENTACAO.md` são registros históricos: não os use como especificação atual nem os atualize.

## Validação

Em `app/`, rode o que corresponder ao escopo da mudança:

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
# Host sem interface: código compartilhado, rede, armazenamento
cargo clippy --locked --no-default-features --all-targets -- -D warnings
cargo test --locked --no-default-features
# Código `cfg(windows)`, a partir do Linux (requer o alvo do rustup e o mingw-w64)
cargo check --locked --target x86_64-pc-windows-gnu
```

- No Linux, `clippy` e `test` sem `--target` não compilam o código `cfg(windows)`; mudanças nele precisam do `cargo check` acima. A CI cobre Windows, desktop Linux e host.
- Não rode testes `#[ignore]` sem pedido explícito: eles podem capturar a tela, abrir câmera e áudio ou executar benchmarks longos.
- Para conferir a interface sem dispositivos nem preferências pessoais, use `cargo run --locked -- --screenshot ./target/qa/chat.png --screenshot-view chat`; os outros modos estão em `README.md`, seção Validação.
- No relato, diga quais verificações não foram executadas.

## Segredos

Convites `lanvox://…?token=…`, backups, bancos e chaves nunca entram no Git, em logs ou em capturas de tela. Em testes e exemplos, use valores fictícios; a CI bloqueia convites com token de aparência real.
