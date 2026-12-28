#include <stdio.h>
#include <string.h>
typedef unsigned char uint8x16_t __attribute__((vector_size(16)));
typedef unsigned long long uint64x2_t __attribute__((vector_size(16)));
typedef unsigned char B __attribute__((vector_size(16)));typedef unsigned long long U __attribute__((vector_size(16)));typedef unsigned char B8 __attribute__((vector_size(8)));typedef unsigned U8 __attribute__((vector_size(8)));
typedef struct{uint64x2_t acc;}G;typedef struct{long p;U a;U8 b;U c[2];}H;
static void px(const char*n,const void*p,int k){const unsigned char*c=p;printf("%s ",n);while(k--)printf("%02x",*c++);puts("");}
__attribute__((noinline)) void g1(G*g){g->acc=(uint8x16_t){3,3,3,3,3,3,3,3,3,3,3,3,3,3,3,3};}
__attribute__((noinline)) void g2(G*g,uint8x16_t v){g->acc=v;}
__attribute__((noinline)) void g3(uint64x2_t*g,uint8x16_t v){*g=v;}
__attribute__((noinline)) void g4(uint64x2_t*g,uint8x16_t v,int i){g[i]=v;}
__attribute__((noinline)) void h1(H*h,B v,B8 w){h->a=(U)v;h->b=(U8)w;h->c[1]=(U)v;}
__attribute__((noinline)) uint64x2_t r1(uint8x16_t v){return v;}
uint64x2_t gl; __attribute__((noinline)) void s1(uint8x16_t v){gl=v;}
int main(void){unsigned char d[16];for(int i=0;i<16;i++)d[i]=i*7+1;uint8x16_t v;memcpy(&v,d,16);G g;H h;uint64x2_t a[2],l;
 px("lit",&(G){(uint64x2_t){1,1}},16);
 memset(&g,9,16);g1(&g);px("g1",&g,16);g2(&g,v);px("g2",&g,16);g3(a,v);g4(a,v,1);px("g34",a,32);memset(&h,0,sizeof h);h1(&h,(B)v,(B8){1,8,15,22,29,36,43,50});px("h",&h,sizeof h);
 l=r1(v);px("r1",&l,16);s1(v);px("s1",&gl,16);l=v;px("l",&l,16);g.acc=v;px("dot",&g,16);uint64x2_t in=v;px("init",&in,16);G gi={v};px("ginit",&gi,16);
 l=1?v:v;px("cond",&l,16);(&g)->acc=v+v;px("arrow",&g,16);return 0;}
