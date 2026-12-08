// fe_physics_jolt: the C layer between Rust and Jolt Physics (D-011).
//
// Only what fe_physics uses is here. Bodies are named by Jolt's BodyID value (index and sequence
// number); FE_JOLT_INVALID_BODY names none. Positions are double precision (JPH_DOUBLE_PRECISION),
// everything else is float. Every translation unit that includes Jolt must be built with the
// defines in build.rs.
#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct FeJoltWorld FeJoltWorld;
typedef struct FeJoltShape FeJoltShape; // a JPH::Shape; each handle holds one reference

#define FE_JOLT_INVALID_BODY 0xffffffffu

// Jolt hands each job to enqueue; the host runs fe_jolt_run_job(system, job) once, on any thread.
typedef void FeJoltEnqueueFn( void* user, void* system, void* job );

typedef struct FeJoltWorldDesc
{
	uint32_t maxBodies;
	uint32_t maxBodyPairs;
	uint32_t maxContactConstraints;
	uint32_t tempAllocatorBytes; // beyond it, temporary allocations fall back to the heap
	float gravity[3];
	FeJoltEnqueueFn* enqueue; // NULL: jobs run on the stepping thread
	void* user;
	uint32_t maxConcurrency; // threads that may run jobs at once, the stepping thread included
} FeJoltWorldDesc;

enum
{
	FE_JOLT_STATIC = 0,
	FE_JOLT_KINEMATIC = 1,
	FE_JOLT_DYNAMIC = 2,
};

typedef struct FeJoltBodyDesc
{
	const FeJoltShape* shape;
	double position[3];
	float rotation[4]; // x, y, z, w
	float linearVelocity[3];
	float angularVelocity[3];
	uint32_t motion; // FE_JOLT_STATIC, _KINEMATIC or _DYNAMIC
	float friction;
	float restitution;
	float linearDamping;
	float angularDamping;
	float gravityFactor;
	uint32_t allowSleeping;
	uint32_t continuous; // linear-cast collision detection for fast bodies
	uint32_t activate;
	uint64_t userData;
} FeJoltBodyDesc;

typedef struct FeJoltBodyState
{
	double position[3];
	float rotation[4];
	float linearVelocity[3];
	float angularVelocity[3];
	uint32_t active;
} FeJoltBodyState;

typedef struct FeJoltHit
{
	uint32_t body;
	float fraction;	   // along the ray or cast, 0..1
	double point[3];   // world space
	float normal[3];   // the surface normal at the hit, pointing out of the body hit
	float penetration; // shape casts that start inside: how deep; 0 otherwise
	uint64_t userData;
} FeJoltHit;

// Shapes: density in kg/m^3, above 0. Capsules lie along Y. A box's convex radius is clamped to its
// smallest half extent. NULL when the shape cannot be built.
FeJoltShape* fe_jolt_shape_box( const float halfExtent[3], float convexRadius, float density );
FeJoltShape* fe_jolt_shape_sphere( float radius, float density );
FeJoltShape* fe_jolt_shape_capsule( float halfHeight, float radius, float density );
FeJoltShape* fe_jolt_shape_convex_hull( const float* points, uint32_t count, float convexRadius, float density );
FeJoltShape* fe_jolt_shape_add_ref( const FeJoltShape* shape );
void fe_jolt_shape_release( const FeJoltShape* shape );

// Worlds.
FeJoltWorld* fe_jolt_world_create( const FeJoltWorldDesc* desc );
void fe_jolt_world_destroy( FeJoltWorld* world );
// Returns Jolt's EPhysicsUpdateError bits: 1 manifold cache full, 2 body pair cache full,
// 4 contact constraints full. The step still completes.
uint32_t fe_jolt_world_step( FeJoltWorld* world, float dt, int collisionSteps );
void fe_jolt_world_optimize( FeJoltWorld* world );
void fe_jolt_world_set_gravity( FeJoltWorld* world, const float gravity[3] );
uint32_t fe_jolt_world_body_count( const FeJoltWorld* world );
uint32_t fe_jolt_world_active_count( const FeJoltWorld* world );

// Bodies. Create returns FE_JOLT_INVALID_BODY when the world is full.
uint32_t fe_jolt_body_create( FeJoltWorld* world, const FeJoltBodyDesc* desc );
void fe_jolt_body_destroy( FeJoltWorld* world, uint32_t body );
int fe_jolt_body_state( const FeJoltWorld* world, uint32_t body, FeJoltBodyState* out ); // 0: no such body
void fe_jolt_body_set_transform( FeJoltWorld* world, uint32_t body, const double position[3], const float rotation[4] );
void fe_jolt_body_set_velocity( FeJoltWorld* world, uint32_t body, const float linear[3], const float angular[3] );
void fe_jolt_body_add_impulse( FeJoltWorld* world, uint32_t body, const float impulse[3] );
void fe_jolt_body_add_impulse_at( FeJoltWorld* world, uint32_t body, const float impulse[3], const double point[3] );
void fe_jolt_body_add_force( FeJoltWorld* world, uint32_t body, const float force[3] );
void fe_jolt_body_move_kinematic( FeJoltWorld* world, uint32_t body, const double position[3], const float rotation[4], float dt );
void fe_jolt_body_set_active( FeJoltWorld* world, uint32_t body, int active );

// Queries: the closest hit, skipping `ignore` (FE_JOLT_INVALID_BODY: none). 1 on a hit.
int fe_jolt_cast_ray( const FeJoltWorld* world, const double origin[3], const float translation[3], uint32_t ignore,
					  FeJoltHit* out );
int fe_jolt_cast_shape( const FeJoltWorld* world, const FeJoltShape* shape, const double position[3], const float rotation[4],
						const float translation[3], uint32_t ignore, FeJoltHit* out );
// Bodies overlapping the shape, each once, sorted; returns how many there are (may exceed capacity).
uint32_t fe_jolt_overlap_shape( const FeJoltWorld* world, const FeJoltShape* shape, const double position[3],
								const float rotation[4], uint32_t ignore, uint32_t* outBodies, uint32_t capacity );

// State (networking rule N9). With bodies == NULL everything is saved; otherwise the listed bodies
// and the contacts touching them. Save returns the size; the bytes stay valid until the next save.
// Restore puts back the bodies the snapshot holds; 0, changing nothing, when one of them is gone.
size_t fe_jolt_save( FeJoltWorld* world, const uint32_t* bodies, size_t count, const uint8_t** data );
int fe_jolt_restore( FeJoltWorld* world, const uint8_t* data, size_t size );

// Runs a job handed to FeJoltEnqueueFn. Exactly once per enqueue.
void fe_jolt_run_job( void* system, void* job );

#ifdef __cplusplus
}
#endif
