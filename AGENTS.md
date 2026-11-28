# Orientações para agentes

Este arquivo contém o contexto mínimo compartilhado para tarefas no Lanvox.

## Antes de editar

1. Leia este arquivo e consulte [ARCHITECTURE.md](ARCHITECTURE.md) para localizar o fluxo afetado.
2. Use `rg` para encontrar os símbolos envolvidos e leia trechos próximos. Não carregue arquivos grandes ou histórico inteiro sem necessidade.
3. Consulte o `README.md` ou o contrato técnico apenas quando a tarefa tocar comportamento descrito neles.
4. Defina o menor conjunto de arquivos que resolve o pedido. Os módulos pertencem ao domínio do problema; não há papéis fixos de agente.

## Mudanças que cruzam módulos

- Protocolo, permissões, identidade ou persistência podem afetar o cliente e o host. Verifique ambos os caminhos e atualize os contratos aplicáveis.
- Mudanças de mídia podem atravessar captura, codec, adaptação, transporte e apresentação. Use o mapa em [`app/src/media/README.md`](app/src/media/README.md).
- Preserve limites de fila, autenticação, idempotência e compatibilidade de banco/protocolo existentes. Não altere esses contratos incidentalmente.
- Atualize o README para mudanças observáveis por usuários e `RELEASE_NOTES.md` ao preparar uma release; não transforme notas históricas em especificação atual.

## Validação

Execute somente as verificações pertinentes ao escopo. A matriz oficial está em `README.md` e `.github/workflows/ci.yml`. Os testes marcados `ignore` podem acessar dispositivos, capturar a tela ou executar benchmarks; não os rode sem uma solicitação explícita e um ambiente apropriado. Informe claramente verificações não executadas.

## Contexto local

`ANALISE_TECNICA.md` e `analise/` são ignorados pelo Git e podem não existir em outros clones. Eles são registros históricos, não pré-requisitos para entender ou concluir uma tarefa. Use os mapas rastreados neste repositório como contexto compartilhado.
