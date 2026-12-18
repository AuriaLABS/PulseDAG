# Miner final consolidado

Estado: **arquitectura del minero externo consolidada; migración nativa PulseHash pendiente**.

La especificación seleccionada y su contrato de integración están en [POW_PULSEHASH_SELECTION_REVIEW.md](POW_PULSEHASH_SELECTION_REVIEW.md). La especificación anterior `POW_SPEC_FINAL.md` y `POW_CURRENT_PATH.md` son evidencia histórica, no instrucciones para la primera red pública.

## Contrato funcional

El miner es una aplicación externa separada del nodo.

### Entrada
- URL del nodo
- dirección del minero
- parámetros locales de loop

### Flujo
- `POST /mining/template`
- minado local PoW
- `POST /mining/submit`

### Responsabilidades
- calcular nonces
- intentar resolver el bloque
- reenviar el bloque al nodo

### No responsabilidades
- no coordina pool
- no reparte trabajo entre workers
- no lleva shares
- no lleva payouts
- no mantiene estado de pool

## Decisión de arquitectura

Toda la lógica de pool, si existe, vive en el nodo o en servicios del lado servidor.

## Algoritmo PoW (testnet pública)

- Perfil seleccionado: PulseHash matrix v1.1 / Q64 / amortiguación D=8 (decisión 2026-12-16).
- La ruta CPU experimental y el verificador explícito están integrados; falta migrar el consenso y la admisión monetaria/RPC reales. KHeavyHash no tendrá compatibilidad ni fallback en la primera red pública.
- La CPU es el camino obligatorio de lanzamiento; la validación GPU física permanece pendiente y separada. No se autoriza minería monetaria ni se afirma soporte GPU PulseHash.

## Expectativas operativas y baseline

Para baseline de rendimiento PoW, metodología repetible y guía para operadores, ver `docs/POW_OPERATOR_BASELINES.md`.
