# rust/eq: banco 1:1 C ↔ Rust

Compara dos binarios en modo `--json` sobre las mismas imágenes y casos
(ADR-004, ADR-005): código de salida de cada paso, eventos (sin `progress` ni
`elapsed`; `version.version` se ignora) y SHA-256 de la imagen al final.

Necesita: `python3`, `faketime`, `dosfstools`, `mtools`, `exfatprogs`, `make`
y un compilador de C (para la referencia), y `unshare -m` con permiso para
montar (root): fija `/dev/urandom` para que el diario genere lo mismo. Sin
`unshare`, las imágenes distintas se comparan por estructura y contenido
(`tests/fsinspect.py`) y el caso sale `ok~`.

```sh
REF=$(rust/eq/ref.sh)                      # C v1.3.0 (o 240a191) → $EQ_DIR/bin/
cargo build --manifest-path rust/Cargo.toml -p xfdefrag-json
rust/eq/eq.py "$REF" "$REF" --quick        # el banco es determinista: todo ok
rust/eq/eq.py "$REF" rust/target/debug/xfdefrag-json
```

Opciones: `--quick` (5 de las 10 imágenes), `--only SUBCADENA` (casos cuyo
nombre la contiene, p. ej. `exfat_8_1_10__crash17`), `--dir DIR` (o `EQ_DIR`;
por defecto el scratchpad de la sesión), `--keep` (conserva `work/` de los
casos que fallan). En `DIR`: `cache/` imágenes generadas (~280 MB con las 10;
se pueden borrar), `work/` ejecuciones, `diffs/` un `.diff` legible por caso
distinto. Sale 0 si todos los casos son iguales.

`mkimg.py` es copia exacta de `herramientas/equivalencia/mkimg.py` de los
archivos del proyecto (banco de la v1.3): no la cambies, o las imágenes dejan de ser las mismas.
