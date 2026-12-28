#include <stdio.h>
#include <string.h>
static unsigned long rs=88172645463325252ul; static unsigned long rnd(void){rs^=rs<<13;rs^=rs>>7;rs^=rs<<17;return rs;}
static void show(int id,const void*p,int n){const unsigned char*c=p;printf("%d:",id);while(n--)printf("%02x",*c++);puts("");}
static void showf(int id,const void*p,int n){const float*c=p;printf("%d:",id);for(n/=4;n--;c++)if(*c!=*c)printf("nan ");else printf("%a ",*c);puts("");}
static void showd(int id,const void*p,int n){const double*c=p;printf("%d:",id);for(n/=8;n--;c++)if(*c!=*c)printf("nan ");else printf("%a ",*c);puts("");}
typedef short V0 __attribute__((vector_size(8))); typedef short V0m __attribute__((vector_size(8)));
V0 g0; struct S0{char c;V0 v;V0 w[2];};
static __attribute__((always_inline)) inline V0 h0(V0 a,V0 b){ a+=b; return a+b; }
__attribute__((noinline)) V0 f0(V0 a,V0 b,V0*p,int k,struct S0*s){ V0 c=b; b=h0(c,(b+(V0){3,7,-1,-1})); b=((V0)((g0*a)!=(g0&(*p)))); for(int j=0;j<k;j++) c=c+c; b=(~(b*g0)); c=((~(c^b))|((c>>12)*(short)-1)); *p=c; g0=b; return a; }
static void t0(void){ struct S0 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V0 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<4;j++) ((short*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V0 z=f0(y[0],y[1],&y[2],r,&s); z=z+0; show(0,&z,sizeof z); show(0,&y[2],sizeof z); show(0,&s.w,sizeof s.w); show(0,&g0,sizeof z); } }
typedef signed char V1 __attribute__((vector_size(16))); typedef signed char V1m __attribute__((vector_size(16)));
V1 g1; struct S1{char c;V1 v;V1 w[2];};
static __attribute__((always_inline)) inline V1 h1(V1 a,V1 b){  return a*b; }
__attribute__((noinline)) V1 f1(V1 a,V1 b,V1*p,int k,struct S1*s){ V1 c=b; a=(((*p)>>1)&(a>>5)); a=((g1>>2)-(g1-c)); c=(k?(~g1):((*p)<<6)); c=h1(c,((V1)(c>a))); b=(~((c|(*p))|(a^c))); *p=c; g1=b; return a; }
static void t1(void){ struct S1 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V1 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<16;j++) ((signed char*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V1 z=f1(y[0],y[1],&y[2],r,&s); z=z+0; show(1,&z,sizeof z); show(1,&y[2],sizeof z); show(1,&s.w,sizeof s.w); show(1,&g1,sizeof z); } }
typedef short V2 __attribute__((vector_size(8))); typedef short V2m __attribute__((vector_size(8)));
V2 g2; struct S2{char c;V2 v;V2 w[2];};
static __attribute__((always_inline)) inline V2 h2(V2 a,V2 b){ b=a; return a-b; }
__attribute__((noinline)) V2 f2(V2 a,V2 b,V2*p,int k,struct S2*s){ V2 c=b; s->w[k&1]=a; c=s->v+s->w[1]; a=(((V2)(a==b))+(a^c)); *p=c; g2=b; return a; }
static void t2(void){ struct S2 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V2 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<4;j++) ((short*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V2 z=f2(y[0],y[1],&y[2],r,&s); z=z+0; show(2,&z,sizeof z); show(2,&y[2],sizeof z); show(2,&s.w,sizeof s.w); show(2,&g2,sizeof z); } }
typedef int V3 __attribute__((vector_size(16))); typedef int V3m __attribute__((vector_size(16)));
V3 g3; struct S3{char c;V3 v;V3 w[2];};
static __attribute__((always_inline)) inline V3 h3(V3 a,V3 b){ b=a; return a-b; }
__attribute__((noinline)) V3 f3(V3 a,V3 b,V3*p,int k,struct S3*s){ V3 c=b; a=((a*(V3){7,3})+(a^g3)); c=(((k?(*p):(*p))-(int)1)|(~((V3){0,100,2,1}<<3))); a=(k?(c*c):(a*(int)3)); c=(((c&b)+(k?c:b))|((a-(int)-1)*(int)-1)); b=(b|c); *p=c; g3=b; return a; }
static void t3(void){ struct S3 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V3 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<4;j++) ((int*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V3 z=f3(y[0],y[1],&y[2],r,&s); z=z+0; show(3,&z,sizeof z); show(3,&y[2],sizeof z); show(3,&s.w,sizeof s.w); show(3,&g3,sizeof z); } }
typedef float V4 __attribute__((vector_size(16))); typedef int V4m __attribute__((vector_size(16)));
V4 g4; struct S4{char c;V4 v;V4 w[2];};
static __attribute__((always_inline)) inline V4 h4(V4 a,V4 b){ b=a; return a+b; }
__attribute__((noinline)) V4 f4(V4 a,V4 b,V4*p,int k,struct S4*s){ V4 c=b; a=h4(a,(g4+b)); b[k&3]=(float)2; *p=c; g4=b; return a; }
static void t4(void){ struct S4 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V4 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<4;j++) ((float*)&x)[j]=(float)(int)(rnd()%2001-1000)/(float)4; y[q]=x; } s.v=y[3]; V4 z=f4(y[0],y[1],&y[2],r,&s); z=z+0; showf(4,&z,sizeof z); showf(4,&y[2],sizeof z); showf(4,&s.w,sizeof s.w); showf(4,&g4,sizeof z); } }
typedef unsigned V5 __attribute__((vector_size(16))); typedef int V5m __attribute__((vector_size(16)));
V5 g5; struct S5{char c;V5 v;V5 w[2];};
static __attribute__((always_inline)) inline V5 h5(V5 a,V5 b){  return a-b; }
__attribute__((noinline)) V5 f5(V5 a,V5 b,V5*p,int k,struct S5*s){ V5 c=b; s->w[k&1]=c; c=s->v+s->w[1]; s->w[k&1]=c; a=s->v+s->w[1]; a[2]=a[3]; *p=c; g5=b; return a; }
static void t5(void){ struct S5 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V5 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<4;j++) ((unsigned*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V5 z=f5(y[0],y[1],&y[2],r,&s); z=z+0; show(5,&z,sizeof z); show(5,&y[2],sizeof z); show(5,&s.w,sizeof s.w); show(5,&g5,sizeof z); } }
typedef unsigned char V6 __attribute__((vector_size(16))); typedef signed char V6m __attribute__((vector_size(16)));
V6 g6; struct S6{char c;V6 v;V6 w[2];};
static __attribute__((always_inline)) inline V6 h6(V6 a,V6 b){  return a+b; }
__attribute__((noinline)) V6 f6(V6 a,V6 b,V6*p,int k,struct S6*s){ V6 c=b; c=((-g6)*(a-(unsigned char)2)); a=((a<<3)-((V6)(a<c))); c=(g6|g6); b=(((a>>5)&(a*g6))&(((*p)|(V6){100,2,2,1,7,1,2,1,1,2,0,5,2,0,5,3})+((*p)<<6))); *p=c; g6=b; return a; }
static void t6(void){ struct S6 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V6 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<16;j++) ((unsigned char*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V6 z=f6(y[0],y[1],&y[2],r,&s); z=z+0; show(6,&z,sizeof z); show(6,&y[2],sizeof z); show(6,&s.w,sizeof s.w); show(6,&g6,sizeof z); } }
typedef int V7 __attribute__((vector_size(8))); typedef int V7m __attribute__((vector_size(8)));
V7 g7; struct S7{char c;V7 v;V7 w[2];};
static __attribute__((always_inline)) inline V7 h7(V7 a,V7 b){ a+=b; return a+b; }
__attribute__((noinline)) V7 f7(V7 a,V7 b,V7*p,int k,struct S7*s){ V7 c=b; c=h7(b,(c|(V7){1})); a=((-(*p))+(~(V7){3,3})); s->w[k&1]=a; a=s->v+s->w[1]; b[0]=c[0]; *p=c; g7=b; return a; }
static void t7(void){ struct S7 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V7 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<2;j++) ((int*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V7 z=f7(y[0],y[1],&y[2],r,&s); z=z+0; show(7,&z,sizeof z); show(7,&y[2],sizeof z); show(7,&s.w,sizeof s.w); show(7,&g7,sizeof z); } }
typedef short V8 __attribute__((vector_size(16))); typedef short V8m __attribute__((vector_size(16)));
V8 g8; struct S8{char c;V8 v;V8 w[2];};
static __attribute__((always_inline)) inline V8 h8(V8 a,V8 b){  return a-b; }
__attribute__((noinline)) V8 f8(V8 a,V8 b,V8*p,int k,struct S8*s){ V8 c=b; c=(((g8+(V8){1,2,3,7})+(short)0)^(((V8){-1,3,7,2,7,3,-1,7}&b)+(short)2)); c=(k?((*p)|a):(g8*b)); a=(b|(V8){100,100,100,1,1,2,3,100}); a=((~(k?a:(V8){1,7,-1,-1,1,2}))*((c*(short)100)>>2)); *p=c; g8=b; return a; }
static void t8(void){ struct S8 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V8 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<8;j++) ((short*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V8 z=f8(y[0],y[1],&y[2],r,&s); z=z+0; show(8,&z,sizeof z); show(8,&y[2],sizeof z); show(8,&s.w,sizeof s.w); show(8,&g8,sizeof z); } }
typedef unsigned char V9 __attribute__((vector_size(16))); typedef signed char V9m __attribute__((vector_size(16)));
V9 g9; struct S9{char c;V9 v;V9 w[2];};
static __attribute__((always_inline)) inline V9 h9(V9 a,V9 b){  return a+b; }
__attribute__((noinline)) V9 f9(V9 a,V9 b,V9*p,int k,struct S9*s){ V9 c=b; c=((V9)((((*p)>>6)|(a*(unsigned char)0))<=(~((V9)(a==(V9){3,5,1}))))); for(int j=0;j<k;j++) b=b-b; b=((k?g9:c)|(b*c)); a[14]=c[0]; *p=c; g9=b; return a; }
static void t9(void){ struct S9 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V9 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<16;j++) ((unsigned char*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V9 z=f9(y[0],y[1],&y[2],r,&s); z=z+0; show(9,&z,sizeof z); show(9,&y[2],sizeof z); show(9,&s.w,sizeof s.w); show(9,&g9,sizeof z); } }
typedef signed char V10 __attribute__((vector_size(16))); typedef signed char V10m __attribute__((vector_size(16)));
V10 g10; struct S10{char c;V10 v;V10 w[2];};
static __attribute__((always_inline)) inline V10 h10(V10 a,V10 b){ a+=b; return a+b; }
__attribute__((noinline)) V10 f10(V10 a,V10 b,V10*p,int k,struct S10*s){ V10 c=b; c=(b^a); b[13]=a[6]; b[6]=b[3]; *p=c; g10=b; return a; }
static void t10(void){ struct S10 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V10 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<16;j++) ((signed char*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V10 z=f10(y[0],y[1],&y[2],r,&s); z=z+0; show(10,&z,sizeof z); show(10,&y[2],sizeof z); show(10,&s.w,sizeof s.w); show(10,&g10,sizeof z); } }
typedef signed char V11 __attribute__((vector_size(8))); typedef signed char V11m __attribute__((vector_size(8)));
V11 g11; struct S11{char c;V11 v;V11 w[2];};
static __attribute__((always_inline)) inline V11 h11(V11 a,V11 b){ b=a; return a*b; }
__attribute__((noinline)) V11 f11(V11 a,V11 b,V11*p,int k,struct S11*s){ V11 c=b; c[2]=a[5]; b[6]=c[5]; *p=c; g11=b; return a; }
static void t11(void){ struct S11 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V11 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<8;j++) ((signed char*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V11 z=f11(y[0],y[1],&y[2],r,&s); z=z+0; show(11,&z,sizeof z); show(11,&y[2],sizeof z); show(11,&s.w,sizeof s.w); show(11,&g11,sizeof z); } }
typedef float V12 __attribute__((vector_size(16))); typedef int V12m __attribute__((vector_size(16)));
V12 g12; struct S12{char c;V12 v;V12 w[2];};
static __attribute__((always_inline)) inline V12 h12(V12 a,V12 b){  return a+b; }
__attribute__((noinline)) V12 f12(V12 a,V12 b,V12*p,int k,struct S12*s){ V12 c=b; b=h12(b,(c*a)); b[k&3]=(float)3; a=((-(*p))*(g12-(*p))); c[2]=c[1]; c=(((b-(V12){3})*(g12-(*p)))-(-((V12){-1,2,-1,1}+(V12){2}))); *p=c; g12=b; return a; }
static void t12(void){ struct S12 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V12 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<4;j++) ((float*)&x)[j]=(float)(int)(rnd()%2001-1000)/(float)4; y[q]=x; } s.v=y[3]; V12 z=f12(y[0],y[1],&y[2],r,&s); z=z+0; showf(12,&z,sizeof z); showf(12,&y[2],sizeof z); showf(12,&s.w,sizeof s.w); showf(12,&g12,sizeof z); } }
typedef int V13 __attribute__((vector_size(16))); typedef int V13m __attribute__((vector_size(16)));
V13 g13; struct S13{char c;V13 v;V13 w[2];};
static __attribute__((always_inline)) inline V13 h13(V13 a,V13 b){ b=a; return a*b; }
__attribute__((noinline)) V13 f13(V13 a,V13 b,V13*p,int k,struct S13*s){ V13 c=b; b=((a^a)*(a|(*p))); a=(~(-a)); s->w[k&1]=a; b=s->v+s->w[1]; c=((((V13)(c!=(*p)))|((*p)-b))-(((*p)^c)^((*p)|b))); *p=c; g13=b; return a; }
static void t13(void){ struct S13 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V13 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<4;j++) ((int*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V13 z=f13(y[0],y[1],&y[2],r,&s); z=z+0; show(13,&z,sizeof z); show(13,&y[2],sizeof z); show(13,&s.w,sizeof s.w); show(13,&g13,sizeof z); } }
typedef unsigned short V14 __attribute__((vector_size(16))); typedef short V14m __attribute__((vector_size(16)));
V14 g14; struct S14{char c;V14 v;V14 w[2];};
static __attribute__((always_inline)) inline V14 h14(V14 a,V14 b){  return a+b; }
__attribute__((noinline)) V14 f14(V14 a,V14 b,V14*p,int k,struct S14*s){ V14 c=b; s->w[k&1]=b; c=s->v+s->w[1]; c[2]=c[4]; a=((V14)((V14){2,2,5,3,1,0,100,1}!=(*p))); *p=c; g14=b; return a; }
static void t14(void){ struct S14 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V14 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<8;j++) ((unsigned short*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V14 z=f14(y[0],y[1],&y[2],r,&s); z=z+0; show(14,&z,sizeof z); show(14,&y[2],sizeof z); show(14,&s.w,sizeof s.w); show(14,&g14,sizeof z); } }
typedef unsigned char V15 __attribute__((vector_size(8))); typedef signed char V15m __attribute__((vector_size(8)));
V15 g15; struct S15{char c;V15 v;V15 w[2];};
static __attribute__((always_inline)) inline V15 h15(V15 a,V15 b){  return a-b; }
__attribute__((noinline)) V15 f15(V15 a,V15 b,V15*p,int k,struct S15*s){ V15 c=b; a=((V15){5}-(*p)); c=(k?(~(c<<1)):((a-b)&(b^b))); a[1]=a[0]; b=h15(b,((V15){1,3,1,5,5}*(unsigned char)1)); *p=c; g15=b; return a; }
static void t15(void){ struct S15 s; memset(&s,0,sizeof s); for(int r=0;r<6;r++){ V15 x,y[4]; for(int q=0;q<4;q++){ for(int j=0;j<8;j++) ((unsigned char*)&x)[j]=(rnd()&3)?rnd():(rnd()&3); y[q]=x; } s.v=y[3]; V15 z=f15(y[0],y[1],&y[2],r,&s); z=z+0; show(15,&z,sizeof z); show(15,&y[2],sizeof z); show(15,&s.w,sizeof s.w); show(15,&g15,sizeof z); } }
int main(void){t0();t1();t2();t3();t4();t5();t6();t7();t8();t9();t10();t11();t12();t13();t14();t15();return 0;}
