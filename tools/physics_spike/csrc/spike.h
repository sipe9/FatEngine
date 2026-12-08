// D-011 physics spike: one small C interface, implemented once over Box3D (fe_b3_*) and once
// over Jolt (fe_jph_*), so the Rust side runs the same scenes on both.
#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct FeSpikeWorld FeSpikeWorld;

// A task the physics library wants run on a worker, and the host's hooks to run it.
typedef void FeTaskFn( void* taskContext );
typedef void* FeEnqueueFn( FeTaskFn* task, void* taskContext, void* user );
typedef void FeFinishFn( void* userTask, void* user );

typedef struct FeSpikeConfig
{
	int workers;		 // threads that may run physics work, the caller's included
	FeEnqueueFn* enqueue; // NULL: the library's own threads (Jolt always uses its own in the spike)
	FeFinishFn* finish;
	void* user;
	int maxBodies;
	int subSteps; // Box3D sub-steps; Jolt collision steps
} FeSpikeConfig;

typedef struct FeSpikeBody
{
	double pos[3];
	float rot[4]; // x, y, z, w
	float lin[3];
	float ang[3];
} FeSpikeBody;

typedef struct FeSpikeHit
{
	int hit;
	int body; // index from add_box, -1 when none
	float fraction;
	double point[3];
	float normal[3];
} FeSpikeHit;

#define FE_SPIKE_DECLARE( p )                                                                                       \
	FeSpikeWorld* p##_create( const FeSpikeConfig* config );                                                     \
	void p##_destroy( FeSpikeWorld* world );                                                                     \
	int p##_add_box( FeSpikeWorld* world, int dynamic, const double pos[3], const float rot[4], const float half[3], \
					 float friction, float density );                                                            \
	void p##_optimize( FeSpikeWorld* world );                                                                    \
	void p##_step( FeSpikeWorld* world, float dt );                                                              \
	void p##_body( FeSpikeWorld* world, int index, FeSpikeBody* out );                                           \
	int p##_awake_count( FeSpikeWorld* world );                                                                  \
	void p##_raycast( FeSpikeWorld* world, const double origin[3], const float translation[3], FeSpikeHit* out ); \
	size_t p##_save( FeSpikeWorld* world, const uint8_t** data );                                                \
	int p##_restore( FeSpikeWorld* world, const uint8_t* data, size_t size );

FE_SPIKE_DECLARE( fe_b3 )
FE_SPIKE_DECLARE( fe_jph )

#ifdef __cplusplus
}
#endif
