# The proof

`proof/statement.txt` holds one formula made of letters and `(A>B)`, read "A implies B". `proof/steps.txt` holds its proof, one step per line, `formula ; reason`:

| Reason | The formula is |
|---|---|
| `K` | `(A>(B>A))` |
| `S` | `((A>(B>C))>((A>B)>(A>C)))` |
| `MP i j` | what step `j` says follows from step `i`: step `j` is `(step i>formula)` |

The last step is the statement. An empty file hands in nothing.

`run` is the checker. It scores 1 for a proof, 0 when nothing is handed in, and -1 for a proof that is wrong.

This work has no switches.
