# Third-party notices

The `tessel-search` executable is built from this project's source (AGPL-3.0-or-later, see
`LICENSE`) and the libraries below. `cargo tree -e normal --features cli` lists the exact set
and versions; each crate's own license file is in its source on crates.io.

## PCRE2

The executable contains PCRE2, compiled from source by the `pcre2-sys` crate.

```
PCRE is a library of functions to support regular expressions whose syntax
and semantics are as close as possible to those of the Perl 5 language.

                       Written by Philip Hazel
     Original API code Copyright (c) 1997-2012 University of Cambridge
          New API code Copyright (c) 2016-2024 University of Cambridge

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

    * Redistributions of source code must retain the above copyright notice,
      this list of conditions and the following disclaimer.

    * Redistributions in binary form must reproduce the above copyright
      notice, this list of conditions and the following disclaimer in the
      documentation and/or other materials provided with the distribution.

    * Neither the name of the University of Cambridge nor the names of its
      contributors may be used to endorse or promote products derived from
      this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE
LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
POSSIBILITY OF SUCH DAMAGE.
```

PCRE2's just-in-time compiler uses SLJIT, by Zoltan Herczeg, under a BSD 2-clause license
with the same conditions for binary redistribution.

## NVIDIA

The executable contains no file of NVIDIA. The kernels for the graphics card
(`src/gpu/kernels/search.cu`) are this project's own source; the PTX in the executable is made from
it with NVIDIA's compiler library NVRTC. `nvcuda.dll` and `nvml.dll` come with the user's NVIDIA
driver, and are loaded only after `tessel-search gpu on`.

## Rust crates

As each crate's manifest states it (taken with `cargo metadata`):

| Crate | License |
|---|---|
| ignore, globset, walkdir, same-file, winapi-util, memchr, aho-corasick, pcre2, pcre2-sys | Unlicense or MIT |
| notify | CC0-1.0 |
| foldhash | Zlib |
| zmij | MIT |
| notify-types, rayon, rayon-core, crossbeam-deque, crossbeam-epoch, crossbeam-utils, either, regex, regex-automata, regex-syntax, bstr, memmap2, serde_core, serde_json, itoa, indexmap, hashbrown, equivalent, bitflags, log, libc, windows-sys, windows-link | MIT or Apache-2.0 |

This executable takes each dual-licensed crate under MIT. MIT license text, as each of those
crates states it with its own copyright line:

```
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
