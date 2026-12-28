#include <stdio.h>
#include <stddef.h>
typedef unsigned char B __attribute__((vector_size(16)));typedef unsigned long long U __attribute__((vector_size(16)));typedef float F __attribute__((vector_size(16)));typedef unsigned U8 __attribute__((vector_size(8)));typedef unsigned char B8 __attribute__((vector_size(8)));typedef double D __attribute__((vector_size(16)));typedef int A4 __attribute__((vector_size(16),aligned(4)));
#define T(X) struct s##X{char c;X v;};
T(B)T(U)T(F)T(U8)T(B8)T(D)T(A4) struct H{long p;U a;U8 b;U c[2];};union N{char c;U u;};
#define Q(X) printf(#X " %zu %zu %zu %zu\n",sizeof(X),_Alignof(X),offsetof(struct s##X,v),sizeof(struct s##X))
int main(void){Q(B);Q(U);Q(F);Q(U8);Q(B8);Q(D);Q(A4);printf("%zu %zu %zu %zu\n",offsetof(struct H,a),offsetof(struct H,b),offsetof(struct H,c),sizeof(struct H));printf("%zu\n",_Alignof(union N));return 0;}
