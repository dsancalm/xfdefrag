# Reglas del port

Comportamientos que el port mantiene siempre (ver `DECISIONS.md`).

1. Una diferencia con la v1.3.0 en `rust/eq` es un fallo del port, nunca del caso. Salvo FAT12/16: desde la v1.5 se rechazan con `old_fat` (ADR-016).
2. Traducción fiel primero: misma estructura, mismos nombres en snake_case, mismos caminos de error y mismos textos de `message`. Se idiomatiza solo cuando `rust/eq` da igual, y se vuelve a pasar.
3. Donde el C devuelve error, Rust devuelve error. `unwrap`/`expect`/`panic!` solo para lo que el C da por imposible, con `// INFALLIBLE: <por qué>`.
4. Aritmética de enteros con el mismo ancho que el C (`u32`, `u64`); donde el C desborda a propósito, `wrapping_*`; donde no, que no pueda desbordar.
5. Los códigos de error (`errcode`) y los textos de los mensajes, idénticos a los de C, incluidos los saltos de línea finales. Salvo los que mandaban al CLI: dicen qué hacer en la app, y `NO_CLI_TEXTS` de `rust/eq/eq.py` traduce el texto viejo al nuevo antes de comparar.
6. Nada de FAT12/16 más allá de reconocerlos y rechazarlos (ADR-016).
7. En `rust/eq`, parar solo se compara cuando no depende del momento: con la entrada estándar cerrada desde el principio, `defrag` y `copy` compiten con el hilo que la lee (también la v1.3: a veces para antes de escribir y a veces no). Para un punto fijo, la salida es una tubería que no se lee hasta que el proceso está parado escribiendo en ella; leer de ella mientras se llena cambia cómo el núcleo agrupa las escrituras y con ello dónde se para.
8. Una familia de casos que da todo igual a la primera se comprueba antes de darla por buena: que los pasos lleguen a donde deben (errores esperados, `recover` que encuentra diario, copia en la unidad viva) y que el banco vea una diferencia provocada.
