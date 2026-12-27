# Reglas del port

A continuación se indican los comportamientos que el port mantiene siempre (ver `DECISIONS.md`).

1. Una diferencia con la v1.3.0 en `rust/eq` es un fallo del port, nunca del caso. La excepción es FAT12/16, que desde la v1.5 se rechazan con `old_fat` (ADR-016).
2. La traducción fiel va primero: misma estructura, mismos nombres en snake_case, mismos caminos de error y mismos textos de `message`. El código se adapta al estilo de Rust solo cuando `rust/eq` da el mismo resultado, y después se vuelve a pasar el banco.
3. Donde el C devuelve error, Rust devuelve error. `unwrap`/`expect`/`panic!` se usan solo para lo que el C da por imposible, con `// INFALLIBLE: <por qué>`.
4. La aritmética de enteros usa el mismo ancho que el C (`u32`, `u64`). Donde el C desborda a propósito se usa `wrapping_*` y, en los demás casos, se garantiza que no se puede desbordar.
5. Los códigos de error (`errcode`) y los textos de los mensajes son idénticos a los de C, incluidos los saltos de línea finales. La excepción son los que remitían al CLI, que ahora indican qué hacer en la app. `NO_CLI_TEXTS` de `rust/eq/eq.py` convierte el texto antiguo en el nuevo antes de comparar.
6. FAT12/16 solo se reconocen y se rechazan (ADR-016).
7. En `rust/eq`, la parada solo se compara cuando no depende del momento. Con la entrada estándar cerrada desde el principio, `defrag` y `copy` compiten con el hilo que la lee. También ocurre en la v1.3, que a veces para antes de escribir y a veces no. Para conseguir un punto fijo, la salida es una tubería que no se lee hasta que el proceso está parado escribiendo en ella. Si se lee mientras se llena, cambia cómo el núcleo agrupa las escrituras y, con ello, dónde se para.
8. Si una familia de casos da todo igual a la primera, se comprueba antes de darla por buena. Los pasos deben llegar a donde corresponde (errores esperados, `recover` que encuentra diario, copia en la unidad viva) y el banco debe detectar una diferencia provocada.
